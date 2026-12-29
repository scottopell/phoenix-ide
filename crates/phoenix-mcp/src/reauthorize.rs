use super::{
    configured_oauth_scopes, matches_required_grant, oauth, prepare_oauth_flow, publish_oauth_flow,
    required_sign_in, supervisor::ReadyReplacement, FlowSnapshot, HttpRouting, McpClientManager,
    McpConnectionBinding, McpOAuthGrantId, McpOAuthRefreshTarget, McpServer, NativeDispatchGuard,
    NativeEligibilityStoreUnavailable, NativeGrantAudience, NativeOAuthGrantCandidate,
    NativeSlotPurpose, OAuthBearer, OAuthTokenWrite, RetainedOAuthRequest, SupervisorState,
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
    FreshRequestNotWithinSavedCeiling,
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
    refresh_target: Option<McpOAuthRefreshTarget>,
    fresh_requested_scopes: Option<Vec<String>>,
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

#[cfg(not(test))]
use tokio::spawn as spawn_owned_attempt;

#[cfg(test)]
fn spawn_owned_attempt<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    use crate::http::DESKTOP_TEST_RESOURCE;
    use crate::oauth::GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT;

    let resource = DESKTOP_TEST_RESOURCE.try_with(Clone::clone).ok();
    let token = GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .try_with(Clone::clone)
        .ok();
    tokio::spawn(async move {
        let future = async move {
            match token {
                Some(url) => GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT.scope(url, future).await,
                None => future.await,
            }
        };
        match resource {
            Some(url) => DESKTOP_TEST_RESOURCE.scope(url, future).await,
            None => future.await,
        }
    })
}

impl McpClientManager {
    pub(super) async fn ready_reauthorization_status(
        &self,
        name: &str,
        handle: &super::SupervisorHandle,
        epoch: u64,
    ) -> super::ReadyReauthorizationStatus {
        use super::ReadyReauthorizationStatus::{NoPendingAttempt, Pending, Unavailable};

        let (nonce, target) = {
            let pending = self.oauth.pending.lock().unwrap();
            let Some(flow) = pending.get(name) else {
                return NoPendingAttempt;
            };
            let Some(target) = flow.ready_reauthorization.clone() else {
                return NoPendingAttempt;
            };
            (flow.state_nonce.clone(), target)
        };
        let Some(id) = target.pending_id_on(handle, epoch) else {
            return NoPendingAttempt;
        };
        if target.refresh_target.is_none() && target.fresh_requested_scopes.is_none() {
            return Pending {
                ready_reauthorization_attempt_id: id,
            };
        }
        let checked = self.ready_attempt_current(name, &nonce, &target).await;
        if matches!(checked, Ok(false)) {
            target.invalidate();
            let _ = self
                .cancel_oauth_authorization(&nonce, super::OAuthCancellation::ReadyAttemptEnded)
                .await;
            return NoPendingAttempt;
        }
        let current = self
            .oauth
            .pending
            .lock()
            .unwrap()
            .get(name)
            .filter(|flow| flow.state_nonce == nonce)
            .and_then(|flow| flow.ready_reauthorization.as_ref())
            .and_then(|target| target.pending_id_on(handle, epoch));
        match current {
            None => NoPendingAttempt,
            Some(_) if checked.is_err() => Unavailable,
            Some(id) => Pending {
                ready_reauthorization_attempt_id: id,
            },
        }
    }

    pub(super) async fn ready_reauthorization_target(
        &self,
        name: &str,
        allow_refresh_bound: bool,
    ) -> Option<ReadyReauthorization> {
        if self.oauth.pending.lock().unwrap().contains_key(name) {
            return None;
        }
        let binding = self.bind_connection(name).await.ok()?;
        let saved = self.oauth.store().token(name).await.ok()??;
        let login_expired = saved.is_expired();
        let refresh_target = saved.token.refresh_target;
        let scopes = saved.token.scopes;
        if (refresh_target.is_some() && !allow_refresh_bound)
            || !self
                .current_replacement_predecessor(&binding, saved.grant_id, refresh_target.is_some())
                .await
                .unwrap_or(false)
            || !allowed_scopes(&scopes, &scopes, configured_oauth_scopes(&binding.config))
        {
            return None;
        }
        let expires_at = super::oauth_config(&binding.config)
            .and_then(|config| config.callback.as_ref())
            .is_none()
            .then(|| phoenix_time::timer::Instant::now() + CONSENT_WINDOW);
        Some(ReadyReauthorization {
            fresh_requested_scopes: None,
            login_expired,
            binding,
            attempt_id: uuid::Uuid::new_v4(),
            predecessor: saved.grant_id,
            refresh_target,
            scopes,
            loopback_registration_id: saved.token.loopback_registration_id,
            claimed: false,
            invalidated: tokio_util::sync::CancellationToken::new(),
            expires_at,
        })
    }

    /// Passive lookup for the direct owner's fresh permission review. This is
    /// a ceiling from a saved grant, not a request or dispatch authorization.
    pub async fn fresh_legacy_scope_ceiling(
        &self,
        name: &str,
        expected: McpOAuthGrantId,
    ) -> Option<Vec<String>> {
        self.fresh_legacy_target(name, expected)
            .await
            .map(|target| target.scopes)
    }

    pub(super) async fn fresh_legacy_target(
        &self,
        name: &str,
        expected: McpOAuthGrantId,
    ) -> Option<ReadyReauthorization> {
        if self.oauth.pending.lock().unwrap().contains_key(name) {
            return None;
        }
        let binding = self.bind_connection(name).await.ok()?;
        let saved = self.raw_legacy_ceiling(&binding, expected).await.ok()??;
        let scopes: Vec<String> = saved.scopes.split(' ').map(str::to_owned).collect();
        if !allowed_scopes(&scopes, &scopes, configured_oauth_scopes(&binding.config))
            || !self
                .current_replacement_predecessor(&binding, expected, false)
                .await
                .ok()?
        {
            return None;
        }
        let deadline = super::oauth_config(&binding.config)
            .and_then(|config| config.callback.as_ref())
            .is_none()
            .then(|| phoenix_time::timer::Instant::now() + CONSENT_WINDOW);
        Some(ReadyReauthorization {
            fresh_requested_scopes: None,
            login_expired: saved.expires_at <= oauth::now_unix(),
            binding,
            attempt_id: uuid::Uuid::new_v4(),
            predecessor: expected,
            refresh_target: None,
            scopes,
            loopback_registration_id: saved.loopback_registration_id,
            claimed: false,
            invalidated: tokio_util::sync::CancellationToken::new(),
            expires_at: deadline,
        })
    }

    async fn raw_legacy_ceiling(
        &self,
        binding: &McpConnectionBinding,
        expected: McpOAuthGrantId,
    ) -> Result<
        Option<phoenix_core::domain::mcp_consent::LegacyScopeSnapshot>,
        NativeEligibilityStoreUnavailable,
    > {
        let Some(url) = super::oauth_resource_url(&binding.config) else {
            return Ok(None);
        };
        let resource = oauth::canonical_resource(url);
        self.oauth
            .store()
            .legacy_scope_snapshot(&binding.server_name, &resource, expected)
            .await
            .map(|saved| saved.filter(|saved| oauth::exact_scope_evidence(&saved.scopes)))
            .map_err(|_| NativeEligibilityStoreUnavailable)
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
        confirmed_predecessor: Option<McpOAuthGrantId>,
    ) -> Result<ReadyReauthorizationStart, ReadyReauthorizationStartError> {
        self.begin_reviewed_ready_flow(name, confirmed_predecessor, None)
            .await
    }

    /// Start a separate explicit request for a matching legacy predecessor.
    /// Neither permission nor account identity is inherited by the new grant.
    ///
    /// # Errors
    /// Refuses missing or mismatched predecessors and requests outside the literal ceiling.
    pub async fn begin_fresh_legacy_reauthorization(
        self: &Arc<Self>,
        name: &str,
        predecessor: McpOAuthGrantId,
        permissions: &str,
    ) -> Result<ReadyReauthorizationStart, ReadyReauthorizationStartError> {
        self.begin_reviewed_ready_flow(name, None, Some((predecessor, permissions)))
            .await
    }

    async fn begin_reviewed_ready_flow(
        self: &Arc<Self>,
        name: &str,
        confirmed_predecessor: Option<McpOAuthGrantId>,
        fresh: Option<(McpOAuthGrantId, &str)>,
    ) -> Result<ReadyReauthorizationStart, ReadyReauthorizationStartError> {
        use ReadyReauthorizationStartError::{ConnectionUnavailable, StartFailed};
        let lookup = || async {
            if let Some((predecessor, _)) = fresh {
                self.fresh_legacy_target(name, predecessor).await
            } else {
                self.ready_reauthorization_target(name, confirmed_predecessor.is_some())
                    .await
                    .filter(|target| target.replacement_predecessor() == confirmed_predecessor)
            }
        };
        let target = lookup().await.ok_or(ConnectionUnavailable)?;
        let fresh_requested_scopes = fresh
            .map(|(_, permissions)| {
                reviewed_legacy_request(
                    permissions,
                    &target.scopes,
                    configured_oauth_scopes(&target.binding.config),
                )
            })
            .transpose()?;
        let (mut flow, url) = self
            .prepare_reviewed_consent(name, &target, fresh_requested_scopes.as_deref())
            .await?;
        let gate = self.oauth.mutation_gate(name);
        let _serial = gate.lock().await;
        let availability = self.oauth.ready_availability_gate(name);
        let _availability = availability.lock().await;
        let mut current = lookup().await.ok_or(ConnectionUnavailable)?;
        if !target.same_target(&current) {
            return Err(ConnectionUnavailable);
        }
        current.fresh_requested_scopes = fresh_requested_scopes;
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

    async fn prepare_reviewed_consent(
        &self,
        name: &str,
        target: &ReadyReauthorization,
        fresh_requested_scopes: Option<&[String]>,
    ) -> Result<(super::PendingAuthFlow, String), ReadyReauthorizationStartError> {
        use ReadyReauthorizationStartError::{ConnectionUnavailable, StartFailed};
        let scopes = fresh_requested_scopes.unwrap_or(&target.scopes);
        let (flow, url) = phoenix_time::timer::timeout(
            super::CONNECT_TIMEOUT,
            prepare_oauth_flow(
                &self.oauth,
                name,
                &target.binding.config,
                None,
                Vec::new(),
                Some(RetainedOAuthRequest {
                    issuer: target
                        .refresh_target
                        .as_ref()
                        .map(|target| target.issuer.clone()),
                    scopes: scopes.to_vec(),
                    owner_selected: fresh_requested_scopes.is_some(),
                    loopback_registration_id: target.loopback_registration_id,
                }),
            ),
        )
        .await
        .map_err(|_| StartFailed)?
        .map_err(|_| StartFailed)?;
        check_consent_scope(&url, scopes)?;
        if target
            .refresh_target
            .as_ref()
            .is_some_and(|expected| *expected != flow.snapshot().refresh_target())
        {
            return Err(ConnectionUnavailable);
        }
        Ok((flow, url))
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
        let result = spawn_owned_attempt(async move {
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
        if !self
            .ready_attempt_current(name, nonce, &target)
            .await
            .unwrap_or(false)
        {
            return Err(OAuthCallbackError::Superseded);
        }
        let (response, desktop) = flow.exchange_for_slot(&self.oauth, name, code).await?;
        let refresh_target = flow.refresh_target();
        if !response.exact_scope_encoding
            || (target.fresh_requested_scopes.is_some()
                && response.scope_observation
                    == phoenix_core::domain::mcp_consent::ScopeObservation::Unproven)
        {
            return Err(OAuthCallbackError::GrantValidation);
        }
        let registration = flow.registration.credentials().clone();
        let record = OAuthTokenWrite {
            consent_request: flow.consent_request,
            scope_observation: response.scope_observation,
            server_name: name.to_owned(),
            refresh_target: Some(refresh_target),
            resource: flow.resource,
            loopback_registration_id: flow.registration.loopback_id(),
            gmail_desktop_binding: desktop.as_ref().map(|guard| guard.binding),
            scopes: response.scopes.unwrap_or(flow.scopes),
            access_token: response.access_token,
            refresh_token: response.refresh_token,
            expires_at: response.expires_at,
        };
        target.validate_replacement_record(&record)?;

        let replacement = McpOAuthGrantId::generate();
        let candidate = McpServer::connect_with_routing(
            name,
            binding.config.clone(),
            Arc::clone(&self.pending_oauth_urls),
            Arc::new(std::sync::RwLock::new(Some(OAuthBearer {
                desktop: desktop.clone(),
                ..OAuthBearer::expiring(record.access_token.clone(), replacement, record.expires_at)
            }))),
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
                    Box::pin(
                        async move { manager.ready_attempt_current(&name, &nonce, &target).await },
                    )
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
                desktop,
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
    ) -> Result<bool, NativeEligibilityStoreUnavailable> {
        let attempt_pending = || {
            !target.invalidated.is_cancelled()
                && target
                    .expires_at
                    .is_none_or(|deadline| deadline > phoenix_time::timer::Instant::now())
                && self
                    .oauth
                    .pending
                    .lock()
                    .unwrap()
                    .get(name)
                    .is_some_and(|flow| {
                        flow.state_nonce == nonce && flow.ready_reauthorization.is_some()
                    })
        };
        if !attempt_pending() || self.disabled_servers.read().await.contains(name) {
            return Ok(false);
        }
        if target.fresh_requested_scopes.is_some() {
            let saved = self
                .raw_legacy_ceiling(&target.binding, target.predecessor)
                .await?;
            if !saved.is_some_and(|saved| {
                saved.loopback_registration_id == target.loopback_registration_id
                    && saved
                        .scopes
                        .split(' ')
                        .eq(target.scopes.iter().map(String::as_str))
            }) {
                return Ok(false);
            }
        } else {
            let Some(saved) = self
                .oauth
                .store()
                .token(name)
                .await
                .map_err(|_| NativeEligibilityStoreUnavailable)?
            else {
                return Ok(false);
            };
            if saved.grant_id != target.predecessor
                || saved.token.scopes != target.scopes
                || saved.token.refresh_target != target.refresh_target
                || saved.token.loopback_registration_id != target.loopback_registration_id
            {
                return Ok(false);
            }
        }
        let predecessor_current = self
            .current_replacement_predecessor(
                &target.binding,
                target.predecessor,
                target.refresh_target.is_some(),
            )
            .await?;
        Ok(predecessor_current && attempt_pending())
    }

    async fn current_replacement_predecessor(
        &self,
        binding: &McpConnectionBinding,
        id: McpOAuthGrantId,
        refresh_bound: bool,
    ) -> Result<bool, NativeEligibilityStoreUnavailable> {
        let name = &binding.server_name;
        let config = &binding.config;
        if super::oauth_config(config).is_none() {
            return Ok(false);
        }
        let Some(url) = super::oauth_resource_url(config) else {
            return Ok(false);
        };
        let slots = self.native_slot_access();
        let snapshot = match super::gmail_desktop_mode(config) {
            super::GmailDesktopMode::Off => {
                let resource = oauth::canonical_resource(url);
                if self
                    .oauth
                    .store()
                    .ready_replacement_grant(name, &resource, refresh_bound)
                    .await
                    .map_err(|_| NativeEligibilityStoreUnavailable)?
                    != Some(id)
                {
                    return Ok(false);
                }
                slots
                    .current_native_snapshot(
                        &self.oauth,
                        name,
                        config,
                        binding.handle.incarnation,
                        binding.epoch,
                    )
                    .await
            }
            super::GmailDesktopMode::Bound(_) if refresh_bound => slots
                .current_candidate_checked(
                    name,
                    config,
                    binding.handle.incarnation,
                    binding.epoch,
                    NativeSlotPurpose::Maintenance,
                    NativeGrantAudience::OwnerReplacement,
                )
                .await?
                .and_then(|(candidate, snapshot)| {
                    (candidate == NativeOAuthGrantCandidate::RefreshBound(id)).then_some(snapshot)
                }),
            super::GmailDesktopMode::Unavailable | super::GmailDesktopMode::Bound(_) => {
                return Ok(false)
            }
        };
        let Some(SupervisorState::Ready(old)) = snapshot.map(|snapshot| snapshot.state) else {
            return Ok(false);
        };
        if !refresh_bound {
            return Ok(old.matches_replacement_predecessor(id));
        }
        Ok(usable_replacement_bearer(&old, id).is_some())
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
        desktop: Option<Arc<super::GmailDesktopDispatch>>,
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
        let commit = {
            let manager = Arc::clone(self);
            let name = name.to_owned();
            let nonce = nonce.to_owned();
            Box::pin(async move {
                if !manager
                    .ready_attempt_current(&name, &nonce, &target)
                    .await
                    .map_err(|_| "ready replacement store unavailable".to_owned())?
                    || record.expires_at <= oauth::now_unix()
                    || desktop.as_ref().is_some_and(|guard| !guard.is_current())
                {
                    return Ok(false);
                }
                let Some(source_matches) = manager.native_slot_access().native_source_matches(
                    &manager.oauth,
                    &name,
                    &target.binding.config,
                ) else {
                    return Ok(false);
                };
                let Some(installed) = ReadyPredecessorAtSave::capture(&target) else {
                    return Ok(false);
                };
                let saved = manager
                    .oauth
                    .store()
                    .replace_ready_token(
                        predecessor,
                        &target.scopes,
                        target.refresh_target.as_ref(),
                        &registration,
                        replacement,
                        &record,
                        &|| {
                            source_matches()
                                && !target.invalidated.is_cancelled()
                                && target
                                    .expires_at
                                    .is_none_or(|at| at > phoenix_time::timer::Instant::now())
                                && record.expires_at > oauth::now_unix()
                                && installed.is_current()
                        },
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
            Err(_) => Err(OAuthCallbackError::ReadyOutcomeUnknown),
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
        self.track_background_task(spawn_owned_attempt(async move {
            let gate = manager.oauth.mutation_gate(&name);
            let serial = gate.lock().await;
            let snapshot = handle.snapshot();
            let pin = super::NativeGrantPin {
                id: replacement,
                audience: NativeGrantAudience::OwnerReplacement,
            };
            if snapshot.epoch != failed_epoch
                || !matches!(snapshot.state, SupervisorState::Failed)
                || manager
                    .native_slot_access()
                    .current_slot(
                        &name,
                        &snapshot.config,
                        pin,
                        handle.incarnation,
                        failed_epoch,
                        NativeSlotPurpose::Maintenance,
                    )
                    .await
                    .is_none()
            {
                return;
            }
            let Ok(epoch) = handle
                .reconfigure_from_source(snapshot.config.clone(), Some(true))
                .await
            else {
                return;
            };
            drop(serial);
            let _ = manager
                .connect_actor_owned(
                    &name,
                    &snapshot.config,
                    &handle,
                    epoch,
                    super::OAuthHandshakeAction::Pinned(pin, super::PinnedRecoveryStep::Reconnect),
                    None,
                )
                .await;
        }));
    }

    async fn discard_ready_candidate(candidate: McpServer) {
        if candidate.transport.shutdown_pinned().await.is_err() {
            tracing::warn!("Unpublished MCP OAuth candidate could not be retired");
        }
    }
}

fn reviewed_legacy_request(
    text: &str,
    saved: &[String],
    configured: &[String],
) -> Result<Vec<String>, ReadyReauthorizationStartError> {
    let outside = ReadyReauthorizationStartError::FreshRequestNotWithinSavedCeiling;
    if !oauth::exact_scope_evidence(text) {
        return Err(outside);
    }
    let requested: Vec<String> = text.split(' ').map(str::to_owned).collect();
    if !allowed_scopes(&requested, saved, configured) {
        return Err(outside);
    }
    Ok(requested)
}

impl ReadyReauthorization {
    pub(super) fn fresh_predecessor(&self) -> Option<McpOAuthGrantId> {
        self.refresh_target.is_none().then_some(self.predecessor)
    }

    pub(super) fn replacement_predecessor(&self) -> Option<McpOAuthGrantId> {
        self.refresh_target.as_ref().map(|_| self.predecessor)
    }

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

    fn validate_replacement_record(
        &self,
        record: &OAuthTokenWrite,
    ) -> Result<(), OAuthCallbackError> {
        let binding = &self.binding;
        if !super::http::valid_access_token(&record.access_token)
            || !allowed_scopes(
                &record.scopes,
                self.fresh_requested_scopes.as_ref().unwrap_or(&self.scopes),
                configured_oauth_scopes(&binding.config),
            )
            || self.refresh_target.as_ref().is_some_and(|expected| {
                record.refresh_target.as_ref() != Some(expected)
                    || record
                        .refresh_token
                        .as_deref()
                        .is_none_or(|token| token.trim().is_empty())
            })
            || record.expires_at <= oauth::now_unix()
            || required_sign_in(&binding.config).is_some_and(|config| {
                super::oauth_resource_url(&binding.config)
                    .is_none_or(|url| !matches_required_grant(config, url, record))
            })
        {
            return Err(OAuthCallbackError::GrantValidation);
        }
        Ok(())
    }

    fn same_target(&self, other: &Self) -> bool {
        self.binding.handle.same_actor(&other.binding.handle)
            && self.binding.epoch == other.binding.epoch
            && self.binding.config == other.binding.config
            && self.predecessor == other.predecessor
            && self.refresh_target == other.refresh_target
            && self.scopes == other.scopes
            && self.loopback_registration_id == other.loopback_registration_id
    }
}

enum ReadyPredecessorAtSave {
    Legacy,
    RefreshBound(Arc<McpServer>, super::OAuthBearer),
}

impl ReadyPredecessorAtSave {
    fn capture(target: &ReadyReauthorization) -> Option<Self> {
        if target.refresh_target.is_none() {
            return Some(Self::Legacy);
        }
        let SupervisorState::Ready(server) = target.binding.handle.snapshot().state else {
            return None;
        };
        let bearer = usable_replacement_bearer(&server, target.predecessor)?;
        Some(Self::RefreshBound(server, bearer))
    }

    fn is_current(&self) -> bool {
        match self {
            Self::Legacy => true,
            Self::RefreshBound(server, expected) => {
                server.is_alive()
                    && server
                        .oauth_bearer
                        .read()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|current| current == expected && current.is_unexpired())
            }
        }
    }
}

fn usable_replacement_bearer(
    server: &McpServer,
    grant: McpOAuthGrantId,
) -> Option<super::OAuthBearer> {
    let bearer = server.oauth_bearer.read().unwrap().clone()?;
    (server.is_alive()
        && bearer.grant_id == grant
        && !bearer.rejected
        && !bearer.suspended
        && bearer.is_unexpired()
        && bearer.can_dispatch())
    .then_some(bearer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_legacy_request_is_explicit_literal_and_bounded() {
        let saved = vec!["one,two".to_owned(), "read".to_owned()];
        let configured = vec!["read".to_owned()];
        assert_eq!(
            reviewed_legacy_request("read", &saved, &configured).unwrap(),
            ["read"]
        );
        assert_eq!(
            reviewed_legacy_request("one,two read", &saved, &configured).unwrap(),
            ["one,two", "read"]
        );
        for unsupported in [
            "",
            "read read",
            "one two read",
            "two,one read",
            "write read",
            "one,two",
        ] {
            assert!(matches!(
                reviewed_legacy_request(unsupported, &saved, &configured),
                Err(ReadyReauthorizationStartError::FreshRequestNotWithinSavedCeiling)
            ));
        }
    }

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
                consent_request: None,
                ready_reauthorization: Some(ReadyReauthorization {
                    fresh_requested_scopes: None,
                    login_expired: false,
                    binding,
                    attempt_id: uuid::Uuid::new_v4(),
                    predecessor: McpOAuthGrantId::generate(),
                    refresh_target: None,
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
