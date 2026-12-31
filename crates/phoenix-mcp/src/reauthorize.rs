use super::{
    configured_oauth_scopes, gmail_desktop_management_upgrade, matches_required_grant, oauth,
    prepare_oauth_flow, publish_oauth_flow, required_sign_in,
    supervisor::{ReadyCutover, ReadyReplacement},
    FlowSnapshot, HttpRouting, McpClientManager, McpConnectionBinding, McpOAuthGrantId,
    McpOAuthRefreshTarget, McpServer, NativeDispatchGuard, NativeEligibilityStoreUnavailable,
    NativeGrantAudience, NativeOAuthGrantCandidate, NativeSlotPurpose, OAuthBearer,
    OAuthTokenWrite, RetainedOAuthRequest, RetainedScopeRequest, SupervisorState,
};
use crate::oauth::OAuthCallbackError;
use phoenix_core::domain::mcp_consent::ScopeObservation;
use phoenix_core::mcp_oauth_grant::{
    exact_gmail_desktop_scopes, GmailDesktopManagementUpgrade, ReadyReplacementScopeCeiling,
    GMAIL_DESKTOP_MANAGEMENT_SCOPES, GMAIL_DESKTOP_READ_SCOPES,
};
use phoenix_time::timer::Instant;
use std::{collections::VecDeque, sync::Arc, time::Duration};
use uuid::Uuid;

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
    NoSupportedLegacyRequest,
    FreshRequestNotWithinSavedCeiling,
    StartFailed,
}

/// Owner-facing evidence about a single ready sign-in, not its slot's current health.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadyReauthorizationResult {
    Saved,
    SavedReconnecting,
    SavedManagement,
    Failed,
    Canceled,
    Superseded,
    Unverified,
}

#[derive(Clone, Copy)]
pub(super) enum ReadyReturnOutcome {
    Saved(McpOAuthGrantId, super::OAuthCompletionConnection),
    Failed,
    Canceled,
    Superseded,
    Unverified,
}

const READY_RETURN_CAPACITY: usize = 128;
const READY_RETURN_RETENTION: Duration = Duration::from_mins(10);

#[derive(Default)]
pub(super) struct ReadyReturns(VecDeque<ReadyReturn>);

struct ReadyReturn {
    slot: String,
    id: Uuid,
    outcome: Option<(ReadyReturnOutcome, Instant)>,
}

impl ReadyReturns {
    pub(super) fn publish(&mut self, slot: &str, id: Uuid) {
        let now = Instant::now();
        self.0
            .retain(|entry| entry.outcome.is_none_or(|(_, expires)| expires > now));
        for earlier in self.0.iter_mut().filter(|earlier| earlier.slot == slot) {
            if earlier
                .outcome
                .is_none_or(|(outcome, _)| matches!(outcome, ReadyReturnOutcome::Saved(..)))
            {
                earlier.outcome =
                    Some((ReadyReturnOutcome::Superseded, now + READY_RETURN_RETENTION));
            }
        }
        if self.0.len() == READY_RETURN_CAPACITY {
            self.0.pop_front();
        }
        self.0.push_back(ReadyReturn {
            slot: slot.to_owned(),
            id,
            outcome: None,
        });
    }

    pub(super) fn finish(&mut self, slot: &str, id: Uuid, outcome: ReadyReturnOutcome) {
        if let Some(entry) = self
            .0
            .iter_mut()
            .find(|entry| entry.slot == slot && entry.id == id)
        {
            // A cancellation, superseding start, or earlier completion already ended this attempt.
            if entry.outcome.is_none() {
                entry.outcome = Some((outcome, Instant::now() + READY_RETURN_RETENTION));
            }
        }
    }

    fn get(&self, slot: &str, id: Uuid) -> Option<ReadyReturnOutcome> {
        let entry = self
            .0
            .iter()
            .find(|entry| entry.slot == slot && entry.id == id)?;
        let (outcome, deadline) = entry.outcome?;
        (deadline > Instant::now()).then_some(outcome)
    }
}

impl McpClientManager {
    /// Read the result for exactly this slot and attempt. This does not admit
    /// tools or expose the saved grant's identity.
    ///
    /// # Panics
    /// Panics if the in-memory result lock is poisoned.
    pub async fn ready_reauthorization_result(
        &self,
        slot: &str,
        id: Uuid,
    ) -> ReadyReauthorizationResult {
        use ReadyReauthorizationResult as Result;
        let outcome = self.oauth.ready_returns.lock().unwrap().get(slot, id);
        match outcome {
            Some(ReadyReturnOutcome::Saved(expected, connection)) => {
                let current = self.oauth.store().token(slot).await;
                let latest = self.oauth.ready_returns.lock().unwrap().get(slot, id);
                if !matches!(latest, Some(ReadyReturnOutcome::Saved(..))) {
                    return if matches!(latest, Some(ReadyReturnOutcome::Superseded)) {
                        Result::Superseded
                    } else {
                        Result::Unverified
                    };
                }
                match current {
                    Ok(Some(current)) if current.grant_id == expected => match connection {
                        super::OAuthCompletionConnection::Normal => Result::Saved,
                        super::OAuthCompletionConnection::ReadyReconnect => {
                            Result::SavedReconnecting
                        }
                        super::OAuthCompletionConnection::SavedManagement => {
                            Result::SavedManagement
                        }
                    },
                    Ok(Some(_)) => Result::Superseded,
                    Ok(None) | Err(_) => Result::Unverified,
                }
            }
            Some(ReadyReturnOutcome::Failed) => Result::Failed,
            Some(ReadyReturnOutcome::Canceled) => Result::Canceled,
            Some(ReadyReturnOutcome::Superseded) => Result::Superseded,
            None | Some(ReadyReturnOutcome::Unverified) => Result::Unverified,
        }
    }
}

fn check_consent_scope(
    url: &str,
    expected: &[String],
) -> Result<(), ReadyReauthorizationStartError> {
    let url = reqwest::Url::parse(url).map_err(|_| ReadyReauthorizationStartError::StartFailed)?;
    let mut scopes = url
        .query_pairs()
        .filter(|(key, _)| key.eq_ignore_ascii_case("scope"));
    match (scopes.next(), scopes.next()) {
        (None, None) if expected.is_empty() => Ok(()),
        (Some((key, value)), None)
            if !expected.is_empty() && key == "scope" && value == expected.join(" ") =>
        {
            Ok(())
        }
        _ => Err(ReadyReauthorizationStartError::ProviderScopeConflict),
    }
}

#[derive(Clone)]
pub(super) struct ReadyReauthorization {
    pub(super) login_expired: bool,
    binding: McpConnectionBinding,
    attempt_id: uuid::Uuid,
    predecessor: McpOAuthGrantId,
    mode: ReadyReauthorizationMode,
    predecessor_scopes: Vec<String>,
    loopback_registration_id: Option<i64>,
    claimed: bool,
    invalidated: tokio_util::sync::CancellationToken,
    expires_at: Option<phoenix_time::timer::Instant>,
}

#[derive(Clone, PartialEq, Eq)]
enum ReadyReauthorizationMode {
    Legacy,
    DiscoveredLegacy(Vec<String>),
    FreshLegacy(Vec<String>),
    RefreshBound(McpOAuthRefreshTarget),
    GmailDesktopManagement {
        refresh_target: McpOAuthRefreshTarget,
        upgrade: GmailDesktopManagementUpgrade,
    },
}

#[derive(Clone, Copy)]
enum ReadyReauthorizationRequest<'a> {
    Retained(Option<McpOAuthGrantId>),
    GmailManagement(McpOAuthGrantId),
    FreshLegacy {
        predecessor: McpOAuthGrantId,
        permissions: &'a str,
    },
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
        if target.refresh_target().is_none() && !target.is_fresh_legacy() {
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
        let mode = match (
            refresh_target,
            gmail_desktop_management_upgrade(&binding.config),
        ) {
            (None, None) => ReadyReauthorizationMode::Legacy,
            (Some(refresh_target), None) => ReadyReauthorizationMode::RefreshBound(refresh_target),
            (Some(refresh_target), Some(upgrade))
                if saved.token.gmail_desktop_binding == Some(upgrade.predecessor())
                    && exact_gmail_desktop_scopes(
                        scopes.iter().map(String::as_str),
                        &GMAIL_DESKTOP_READ_SCOPES,
                    )
                    && saved.token.loopback_registration_id.is_none() =>
            {
                ReadyReauthorizationMode::GmailDesktopManagement {
                    refresh_target,
                    upgrade,
                }
            }
            (_, Some(_)) => return None,
        };
        let expires_at = super::oauth_config(&binding.config)
            .and_then(|config| config.callback.as_ref())
            .is_none()
            .then(|| phoenix_time::timer::Instant::now() + CONSENT_WINDOW);
        Some(ReadyReauthorization {
            login_expired,
            binding,
            attempt_id: uuid::Uuid::new_v4(),
            predecessor: saved.grant_id,
            mode,
            predecessor_scopes: scopes,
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
            .map(|target| target.predecessor_scopes)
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
            login_expired: saved.expires_at <= oauth::now_unix(),
            binding,
            attempt_id: uuid::Uuid::new_v4(),
            predecessor: expected,
            mode: ReadyReauthorizationMode::Legacy,
            predecessor_scopes: scopes,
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
        self.begin_confirmed_reauthorization(name, confirmed_predecessor, false)
            .await
    }

    /// Start a replacement for the exact permission choice shown to the owner.
    ///
    /// # Errors
    /// Rejects a stale confirmation or a target that cannot start sign-in.
    pub async fn begin_confirmed_reauthorization(
        self: &Arc<Self>,
        name: &str,
        confirmed_predecessor: Option<McpOAuthGrantId>,
        gmail_management: bool,
    ) -> Result<ReadyReauthorizationStart, ReadyReauthorizationStartError> {
        let request = if gmail_management {
            ReadyReauthorizationRequest::GmailManagement(
                confirmed_predecessor
                    .ok_or(ReadyReauthorizationStartError::ConnectionUnavailable)?,
            )
        } else {
            ReadyReauthorizationRequest::Retained(confirmed_predecessor)
        };
        self.begin_reviewed_ready_flow(name, request).await
    }

    /// Start a separate explicit request for a matching legacy predecessor.
    /// Neither permission nor account identity is inherited by the new grant.
    ///
    /// # Errors
    /// Rejects stale predecessors, invalid scopes, or unavailable sign-in.
    pub async fn begin_fresh_legacy_reauthorization(
        self: &Arc<Self>,
        name: &str,
        predecessor: McpOAuthGrantId,
        permissions: &str,
    ) -> Result<ReadyReauthorizationStart, ReadyReauthorizationStartError> {
        self.begin_reviewed_ready_flow(
            name,
            ReadyReauthorizationRequest::FreshLegacy {
                predecessor,
                permissions,
            },
        )
        .await
    }

    async fn begin_reviewed_ready_flow(
        self: &Arc<Self>,
        name: &str,
        request: ReadyReauthorizationRequest<'_>,
    ) -> Result<ReadyReauthorizationStart, ReadyReauthorizationStartError> {
        use ReadyReauthorizationStartError::{ConnectionUnavailable, StartFailed};
        let target = self.reviewed_ready_target(name, request).await?;
        let (mut flow, url) = self.prepare_reviewed_consent(name, &target).await?;
        let gate = self.oauth.mutation_gate(name);
        let _serial = gate.lock().await;
        let availability = self.oauth.ready_availability_gate(name);
        let _availability = availability.lock().await;
        let mut current = self.reviewed_ready_target(name, request).await?;
        if !target.same_target(&current) {
            return Err(ConnectionUnavailable);
        }
        if matches!(current.mode, ReadyReauthorizationMode::Legacy) {
            current.mode = ReadyReauthorizationMode::DiscoveredLegacy(flow.scopes.clone());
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

    async fn reviewed_ready_target(
        &self,
        name: &str,
        request: ReadyReauthorizationRequest<'_>,
    ) -> Result<ReadyReauthorization, ReadyReauthorizationStartError> {
        use ReadyReauthorizationStartError::ConnectionUnavailable;
        let target = match request {
            ReadyReauthorizationRequest::Retained(predecessor) => {
                let target = self
                    .ready_reauthorization_target(name, predecessor.is_some())
                    .await
                    .filter(|target| {
                        target.replacement_predecessor() == predecessor
                            && target.management_upgrade().is_none()
                    });
                match target {
                    Some(target) if matches!(target.mode, ReadyReauthorizationMode::Legacy) => {
                        Some(
                            self.fresh_legacy_target(name, target.predecessor)
                                .await
                                .ok_or(ReadyReauthorizationStartError::NoSupportedLegacyRequest)?,
                        )
                    }
                    target => target,
                }
            }
            ReadyReauthorizationRequest::GmailManagement(predecessor) => self
                .ready_reauthorization_target(name, true)
                .await
                .filter(|target| {
                    target.replacement_predecessor() == Some(predecessor)
                        && target.management_upgrade().is_some()
                }),
            ReadyReauthorizationRequest::FreshLegacy {
                predecessor,
                permissions,
            } => {
                let mut target = self
                    .fresh_legacy_target(name, predecessor)
                    .await
                    .ok_or(ConnectionUnavailable)?;
                let scopes = reviewed_legacy_request(
                    permissions,
                    &target.predecessor_scopes,
                    configured_oauth_scopes(&target.binding.config),
                )?;
                target.mode = ReadyReauthorizationMode::FreshLegacy(scopes);
                Some(target)
            }
        };
        target.ok_or(ConnectionUnavailable)
    }

    async fn prepare_reviewed_consent(
        &self,
        name: &str,
        target: &ReadyReauthorization,
    ) -> Result<(super::PendingAuthFlow, String), ReadyReauthorizationStartError> {
        use ReadyReauthorizationStartError::{ConnectionUnavailable, StartFailed};
        let discovering = matches!(target.mode, ReadyReauthorizationMode::Legacy);
        let use_bound_proxy = discovering && target.has_legacy_google_identity_proxy();
        let scope_request = if discovering {
            RetainedScopeRequest::Discover
        } else {
            RetainedScopeRequest::Explicit {
                scopes: target.requested_scopes(),
                source: target.consent_source(),
            }
        };
        let (flow, url) = phoenix_time::timer::timeout(
            super::CONNECT_TIMEOUT,
            prepare_oauth_flow(
                &self.oauth,
                name,
                &target.binding.config,
                None,
                Vec::new(),
                Some(RetainedOAuthRequest {
                    issuer: target.refresh_target().map(|target| target.issuer.clone()),
                    scope_request,
                    loopback_registration_id: target.loopback_registration_id,
                }),
            ),
        )
        .await
        .map_err(|_| StartFailed)?
        .map_err(|error| {
            if matches!(error, oauth::OAuthRequestError::AmbiguousLegacyChallenge)
                || (use_bound_proxy
                    && matches!(
                        error,
                        oauth::OAuthRequestError::Rejected(_)
                            | oauth::OAuthRequestError::Permanent(_)
                    ))
            {
                ReadyReauthorizationStartError::NoSupportedLegacyRequest
            } else {
                StartFailed
            }
        })?;
        check_consent_scope(&url, &flow.scopes)?;
        if discovering
            && (!flow.consent_request.as_ref().is_some_and(|request| {
                matches!(
                    request.scope,
                    phoenix_core::domain::mcp_consent::EffectiveScopeV1::Explicit(_)
                )
            }) || !supported_discovered_request(
                &flow.scopes,
                scope_ceiling(&target.predecessor_scopes, use_bound_proxy),
                configured_oauth_scopes(&target.binding.config),
            ))
        {
            return Err(ReadyReauthorizationStartError::NoSupportedLegacyRequest);
        }
        if target
            .refresh_target()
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
            let id = target.attempt_id;
            let result = manager
                .finish_ready_reauthorization(&name, &nonce, &code, flow, target)
                .await;
            let outcome = match result {
                Ok((grant, connection)) => ReadyReturnOutcome::Saved(grant, connection),
                Err(OAuthCallbackError::ReadyOutcomeUnknown | OAuthCallbackError::Persistence) => {
                    ReadyReturnOutcome::Unverified
                }
                Err(OAuthCallbackError::Superseded) => ReadyReturnOutcome::Superseded,
                Err(
                    OAuthCallbackError::Transport
                    | OAuthCallbackError::TokenEndpoint(..)
                    | OAuthCallbackError::InvalidTokenResponse
                    | OAuthCallbackError::GrantValidation
                    | OAuthCallbackError::ReadyHandshake,
                ) => ReadyReturnOutcome::Failed,
                Err(
                    OAuthCallbackError::StateMismatch
                    | OAuthCallbackError::MissingIssuer
                    | OAuthCallbackError::IssuerMismatch
                    | OAuthCallbackError::Reconnect
                    | OAuthCallbackError::ReadyReconnect,
                ) => ReadyReturnOutcome::Unverified,
            };
            manager
                .oauth
                .ready_returns
                .lock()
                .unwrap()
                .finish(&name, id, outcome);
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

    #[allow(clippy::too_many_lines)]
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
            .map_err(|_| OAuthCallbackError::ReadyOutcomeUnknown)?
        {
            return Err(OAuthCallbackError::Superseded);
        }
        let (response, desktop) = flow
            .exchange_for_slot(
                &self.oauth,
                name,
                code,
                target.uses_legacy_google_identity_proxy(),
            )
            .await?;
        let refresh_target = flow.refresh_target();
        if !response.exact_scope_encoding
            || (target.is_fresh_legacy()
                && response.scope_observation == ScopeObservation::Unproven)
            || (target.uses_legacy_google_identity_proxy()
                && response.scope_observation != ScopeObservation::Reported)
        {
            return Err(OAuthCallbackError::GrantValidation);
        }
        let gmail_desktop_binding = match target.management_upgrade() {
            Some(upgrade) => {
                if !desktop.as_ref().is_some_and(|guard| {
                    guard.binding == upgrade.predecessor() && guard.is_current()
                }) {
                    return Err(OAuthCallbackError::Superseded);
                }
                Some(upgrade.target())
            }
            None => desktop.as_ref().map(|guard| guard.binding),
        };
        let registration = flow.registration.credentials().clone();
        let record = OAuthTokenWrite {
            consent_request: flow.consent_request,
            scope_observation: response.scope_observation,
            server_name: name.to_owned(),
            refresh_target: Some(refresh_target),
            resource: flow.resource,
            loopback_registration_id: flow.registration.loopback_id(),
            gmail_desktop_binding,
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
        if target.is_fresh_legacy() {
            let saved = self
                .raw_legacy_ceiling(&target.binding, target.predecessor)
                .await?;
            if !saved.is_some_and(|saved| {
                saved.loopback_registration_id == target.loopback_registration_id
                    && saved
                        .scopes
                        .split(' ')
                        .eq(target.predecessor_scopes.iter().map(String::as_str))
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
                || saved.token.scopes != target.predecessor_scopes
                || saved.token.refresh_target.as_ref() != target.refresh_target()
                || saved.token.loopback_registration_id != target.loopback_registration_id
                || target.management_upgrade().is_some_and(|upgrade| {
                    saved.token.gmail_desktop_binding != Some(upgrade.predecessor())
                        || gmail_desktop_management_upgrade(&target.binding.config) != Some(upgrade)
                })
            {
                return Ok(false);
            }
        }
        let predecessor_current = self
            .current_replacement_predecessor(
                &target.binding,
                target.predecessor,
                target.refresh_target().is_some(),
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
        let attempt_id = target.attempt_id;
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
                    return Ok(None);
                }
                let Some(source_matches) = manager.native_slot_access().native_source_matches(
                    &manager.oauth,
                    &name,
                    &target.binding.config,
                ) else {
                    return Ok(None);
                };
                let Some(installed) = ReadyPredecessorAtSave::capture(&target) else {
                    return Ok(None);
                };
                let can_commit = || {
                    source_matches()
                        && !target.invalidated.is_cancelled()
                        && target
                            .expires_at
                            .is_none_or(|at| at > phoenix_time::timer::Instant::now())
                        && record.expires_at > oauth::now_unix()
                        && installed.is_current()
                };
                let saved = target
                    .persist_replacement(
                        manager.oauth.store().as_ref(),
                        &registration,
                        replacement,
                        &record,
                        &can_commit,
                    )
                    .await?;
                if saved.is_some() {
                    manager
                        .clear_pending_oauth_flow(&name, super::PendingOAuthEnd::Committed)
                        .await;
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
        if matches!(outcome, Ok(ReadyReplacement::SaveFailed(_)) | Err(_)) {
            self.oauth.ready_returns.lock().unwrap().finish(
                name,
                attempt_id,
                ReadyReturnOutcome::Unverified,
            );
        }
        drop(enabled);
        drop(serial);
        self.finish_ready_cutover(name, handle, reset, replacement, outcome)
            .await
    }

    async fn finish_ready_cutover(
        self: &Arc<Self>,
        name: &str,
        handle: super::SupervisorHandle,
        reset: Arc<super::SessionReset>,
        replacement: McpOAuthGrantId,
        outcome: Result<ReadyReplacement, String>,
    ) -> Result<super::OAuthCompletionConnection, OAuthCallbackError> {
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
                #[cfg(feature = "ready-return-test-support")]
                self.oauth.store().after_ready_save_failed_for_test().await;
                Self::discard_ready_candidate(candidate).await;
                Err(OAuthCallbackError::ReadyOutcomeUnknown)
            }
            Ok(ReadyReplacement::CommittedButUnavailable(candidate, failed_epoch)) => {
                Self::discard_ready_candidate(candidate).await;
                self.recover_committed_reauthorization(name, handle, failed_epoch, replacement);
                Ok(super::OAuthCompletionConnection::ReadyReconnect)
            }
            Ok(ReadyReplacement::SavedManagement(candidate)) => {
                Self::discard_ready_candidate(candidate).await;
                Ok(super::OAuthCompletionConnection::SavedManagement)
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
                .reconfigure_from_source(
                    snapshot.config.clone(),
                    Some(crate::McpConfigSource::TrustedNativeUser),
                )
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

fn scope_ceiling(
    scopes: &[String],
    bound_google_identity_proxy: bool,
) -> ReadyReplacementScopeCeiling<'_> {
    if bound_google_identity_proxy {
        ReadyReplacementScopeCeiling::LegacyGoogleIdentity(scopes)
    } else {
        ReadyReplacementScopeCeiling::Literal(scopes)
    }
}

fn supported_discovered_request(
    scopes: &[String],
    ceiling: ReadyReplacementScopeCeiling<'_>,
    configured: &[String],
) -> bool {
    let text = scopes.join(" ");
    oauth::exact_scope_evidence(&text)
        && scopes
            .iter()
            .all(|scope| oauth::is_exact_scope_token(scope))
        && ceiling.covers(&text)
        && configured.iter().all(|scope| scopes.contains(scope))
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
        (self.refresh_target().is_none()).then_some(self.predecessor)
    }

    pub(super) fn replacement_predecessor(&self) -> Option<McpOAuthGrantId> {
        self.refresh_target().map(|_| self.predecessor)
    }

    fn refresh_target(&self) -> Option<&McpOAuthRefreshTarget> {
        match &self.mode {
            ReadyReauthorizationMode::Legacy
            | ReadyReauthorizationMode::DiscoveredLegacy(_)
            | ReadyReauthorizationMode::FreshLegacy(_) => None,
            ReadyReauthorizationMode::RefreshBound(target)
            | ReadyReauthorizationMode::GmailDesktopManagement {
                refresh_target: target,
                ..
            } => Some(target),
        }
    }

    pub(super) fn management_upgrade(&self) -> Option<GmailDesktopManagementUpgrade> {
        match &self.mode {
            ReadyReauthorizationMode::GmailDesktopManagement { upgrade, .. } => Some(*upgrade),
            ReadyReauthorizationMode::Legacy
            | ReadyReauthorizationMode::DiscoveredLegacy(_)
            | ReadyReauthorizationMode::FreshLegacy(_)
            | ReadyReauthorizationMode::RefreshBound(_) => None,
        }
    }

    fn is_fresh_legacy(&self) -> bool {
        matches!(
            self.mode,
            ReadyReauthorizationMode::FreshLegacy(_)
                | ReadyReauthorizationMode::DiscoveredLegacy(_)
        )
    }

    fn has_legacy_google_identity_proxy(&self) -> bool {
        super::oauth_config(&self.binding.config)
            .is_some_and(|oauth| oauth.legacy_google_identity_proxy.is_some())
    }

    fn uses_legacy_google_identity_proxy(&self) -> bool {
        matches!(self.mode, ReadyReauthorizationMode::DiscoveredLegacy(_))
            && self.has_legacy_google_identity_proxy()
    }

    fn consent_source(&self) -> phoenix_core::domain::mcp_consent::ConsentSource {
        use phoenix_core::domain::mcp_consent::ConsentSource;
        match self.mode {
            ReadyReauthorizationMode::FreshLegacy(_) => ConsentSource::OwnerReviewedFreshRequest,
            ReadyReauthorizationMode::GmailDesktopManagement { .. } => {
                ConsentSource::DesktopConfiguration
            }
            ReadyReauthorizationMode::Legacy
            | ReadyReauthorizationMode::DiscoveredLegacy(_)
            | ReadyReauthorizationMode::RefreshBound(_) => ConsentSource::SavedGrant,
        }
    }

    fn requested_scopes(&self) -> Vec<String> {
        match &self.mode {
            ReadyReauthorizationMode::GmailDesktopManagement { .. } => {
                GMAIL_DESKTOP_MANAGEMENT_SCOPES.map(str::to_owned).into()
            }
            ReadyReauthorizationMode::DiscoveredLegacy(scopes)
            | ReadyReauthorizationMode::FreshLegacy(scopes) => scopes.clone(),
            ReadyReauthorizationMode::Legacy | ReadyReauthorizationMode::RefreshBound(_) => {
                self.predecessor_scopes.clone()
            }
        }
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

    pub(super) fn return_id(&self) -> Uuid {
        self.attempt_id
    }

    pub(super) fn is_claimed(&self) -> bool {
        self.claimed
    }

    pub(super) fn invalidate(&self) {
        self.invalidated.cancel();
    }

    async fn persist_replacement(
        &self,
        store: &dyn oauth::OAuthStore,
        registration: &oauth::OAuthRegistrationRecord,
        replacement: McpOAuthGrantId,
        record: &OAuthTokenWrite,
        can_commit: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<ReadyCutover>, String> {
        match &self.mode {
            ReadyReauthorizationMode::GmailDesktopManagement {
                refresh_target,
                upgrade,
            } => Ok(store
                .upgrade_gmail_desktop_grant(
                    self.predecessor,
                    &self.predecessor_scopes,
                    refresh_target,
                    *upgrade,
                    replacement,
                    record,
                    can_commit,
                )
                .await?
                .then_some(ReadyCutover::SaveManagement)),
            ReadyReauthorizationMode::Legacy
            | ReadyReauthorizationMode::DiscoveredLegacy(_)
            | ReadyReauthorizationMode::FreshLegacy(_)
            | ReadyReauthorizationMode::RefreshBound(_) => Ok(store
                .replace_ready_token(
                    self.predecessor,
                    scope_ceiling(
                        &self.predecessor_scopes,
                        self.uses_legacy_google_identity_proxy(),
                    ),
                    self.refresh_target(),
                    registration,
                    replacement,
                    record,
                    can_commit,
                )
                .await?
                .then_some(ReadyCutover::Serve)),
        }
    }

    fn validate_replacement_record(
        &self,
        record: &OAuthTokenWrite,
    ) -> Result<(), OAuthCallbackError> {
        let config = &self.binding.config;
        let matches_grant = if let Some(upgrade) = self.management_upgrade() {
            record.gmail_desktop_binding == Some(upgrade.target())
                && record.resource == super::gmail_desktop::RESOURCE
                && record.loopback_registration_id.is_none()
                && exact_gmail_desktop_scopes(
                    record.scopes.iter().map(String::as_str),
                    &GMAIL_DESKTOP_MANAGEMENT_SCOPES,
                )
        } else {
            let configured = configured_oauth_scopes(config);
            let scope_match = match &self.mode {
                ReadyReauthorizationMode::DiscoveredLegacy(requested) => {
                    let bound = self.uses_legacy_google_identity_proxy();
                    supported_discovered_request(
                        &record.scopes,
                        scope_ceiling(requested, bound),
                        configured,
                    ) && scope_ceiling(&self.predecessor_scopes, bound)
                        .covers(&record.scopes.join(" "))
                }
                ReadyReauthorizationMode::FreshLegacy(scopes) => {
                    allowed_scopes(&record.scopes, scopes, configured)
                }
                ReadyReauthorizationMode::Legacy
                | ReadyReauthorizationMode::RefreshBound(_)
                | ReadyReauthorizationMode::GmailDesktopManagement { .. } => {
                    allowed_scopes(&record.scopes, &self.predecessor_scopes, configured)
                }
            };
            scope_match
                && required_sign_in(config).is_none_or(|required| {
                    super::oauth_resource_url(config)
                        .is_some_and(|url| matches_required_grant(required, url, record))
                })
        };
        if !super::http::valid_access_token(&record.access_token)
            || !matches_grant
            || self.refresh_target().is_some_and(|expected| {
                record.refresh_target.as_ref() != Some(expected)
                    || record
                        .refresh_token
                        .as_deref()
                        .is_none_or(|token| token.trim().is_empty())
            })
            || record.expires_at <= oauth::now_unix()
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
            && self.mode == other.mode
            && self.predecessor_scopes == other.predecessor_scopes
            && self.loopback_registration_id == other.loopback_registration_id
    }
}

enum ReadyPredecessorAtSave {
    Legacy,
    RefreshBound(Arc<McpServer>, super::OAuthBearer),
}

impl ReadyPredecessorAtSave {
    fn capture(target: &ReadyReauthorization) -> Option<Self> {
        if target.refresh_target().is_none() {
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

    #[tokio::test(start_paused = true)]
    async fn ready_return_evidence_is_exact_terminal_and_bounded() {
        use super::super::OAuthCompletionConnection;
        use ReadyReauthorizationResult as Result;

        let manager = McpClientManager::new();
        let slot = "ready-slot";
        let attempt = Uuid::new_v4();
        let token = OAuthTokenWrite {
            consent_request: None,
            scope_observation: ScopeObservation::Unproven,
            server_name: slot.to_owned(),
            refresh_target: None,
            resource: "https://fixture.invalid/mcp".to_owned(),
            loopback_registration_id: None,
            gmail_desktop_binding: None,
            scopes: vec!["fixture.read".to_owned()],
            access_token: "fixture".to_owned(),
            refresh_token: None,
            expires_at: i64::MAX,
        };
        let store = manager.oauth.store();
        let grant = store.replace_token(&token).await.unwrap();
        let read = |id| manager.ready_reauthorization_result(slot, id);
        assert_eq!(read(attempt).await, Result::Unverified);
        {
            let mut returns = manager.oauth.ready_returns.lock().unwrap();
            returns.publish(slot, attempt);
            returns.finish(slot, attempt, ReadyReturnOutcome::Superseded);
            returns.finish(
                slot,
                attempt,
                ReadyReturnOutcome::Saved(grant, OAuthCompletionConnection::Normal),
            );
        }
        assert_eq!(read(attempt).await, Result::Superseded);

        for (connection, expected) in [
            (
                OAuthCompletionConnection::ReadyReconnect,
                Result::SavedReconnecting,
            ),
            (
                OAuthCompletionConnection::SavedManagement,
                Result::SavedManagement,
            ),
        ] {
            let id = Uuid::new_v4();
            {
                let mut returns = manager.oauth.ready_returns.lock().unwrap();
                returns.publish(slot, id);
                returns.finish(slot, id, ReadyReturnOutcome::Saved(grant, connection));
            }
            assert_eq!(read(id).await, expected);
            assert_eq!(
                manager.ready_reauthorization_result("other-slot", id).await,
                Result::Unverified
            );
        }
        phoenix_time::timer::advance(READY_RETURN_RETENTION).await;
        assert_eq!(read(attempt).await, Result::Unverified);

        let mut returns = manager.oauth.ready_returns.lock().unwrap();
        returns.publish(slot, attempt);
        for _ in 0..READY_RETURN_CAPACITY {
            returns.publish(slot, Uuid::new_v4());
        }
        returns.finish(slot, attempt, ReadyReturnOutcome::Failed);
        assert_eq!(returns.0.len(), READY_RETURN_CAPACITY);
        assert!(returns.get(slot, attempt).is_none());
    }

    const LEGACY_LITERAL_SCOPES: [&str; 5] = [
        "fixture.one",
        "fixture.two",
        "fixture.three",
        "fixture.four",
        "fixture.five",
    ];
    const GOOGLE_EMAIL: &str = "https://www.googleapis.com/auth/userinfo.email";
    const GOOGLE_PROFILE: &str = "https://www.googleapis.com/auth/userinfo.profile";

    fn legacy_scopes(email: &str, profile: &str) -> Vec<String> {
        LEGACY_LITERAL_SCOPES
            .into_iter()
            .chain([email, profile])
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn legacy_discovery_does_not_guess_identity_scope_aliases() {
        let requested = legacy_scopes("email", "profile");
        let saved = legacy_scopes(GOOGLE_EMAIL, GOOGLE_PROFILE);
        assert_eq!(
            requested
                .iter()
                .filter(|scope| saved.contains(scope))
                .count(),
            5
        );
        assert!(!supported_discovered_request(
            &requested,
            ReadyReplacementScopeCeiling::Literal(&saved),
            &[]
        ));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn opted_in_legacy_replacement_aliases_google_identity_only_in_ceilings() {
        let url = "https://fixture.invalid/mcp";
        let issuer = "https://fixture.invalid";
        let token_endpoint = "https://fixture.invalid/token";
        let client_id = "public-fixture";
        let entry = serde_json::json!({
            "type": "http",
            "url": url,
            "oauth": {
                "clientId": client_id,
                "scopes": LEGACY_LITERAL_SCOPES[0],
                "legacyGoogleIdentityScopes": {
                    "issuer": issuer,
                    "authorizationEndpoint": "https://fixture.invalid/authorize",
                    "tokenEndpoint": token_endpoint,
                    "clientId": client_id,
                },
            },
        });
        let imported = McpClientManager::classify_config_entry("fixture", &entry).unwrap();
        assert!(super::super::oauth_config(&imported)
            .unwrap()
            .legacy_google_identity_proxy
            .is_none());
        let config = McpClientManager::classify_native_config_entry("fixture", &entry).unwrap();
        assert!(required_sign_in(&config).is_none());
        let mut required = super::super::oauth_config(&config).unwrap().clone();
        let requested = legacy_scopes("email", "profile");
        let mut target = ReadyReauthorization {
            login_expired: false,
            binding: McpConnectionBinding {
                server_name: "fixture".into(),
                handle: super::super::SupervisorHandle::connecting(config.clone()),
                epoch: 0,
                config,
                native_grant: None,
            },
            attempt_id: uuid::Uuid::new_v4(),
            predecessor: McpOAuthGrantId::generate(),
            mode: ReadyReauthorizationMode::DiscoveredLegacy(requested.clone()),
            predecessor_scopes: legacy_scopes(GOOGLE_EMAIL, GOOGLE_PROFILE),
            loopback_registration_id: None,
            claimed: false,
            invalidated: tokio_util::sync::CancellationToken::new(),
            expires_at: None,
        };
        assert!(supported_discovered_request(
            &requested,
            scope_ceiling(
                &target.predecessor_scopes,
                target.uses_legacy_google_identity_proxy(),
            ),
            &required.scopes,
        ));

        let record = OAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Reported,
            gmail_desktop_binding: None,
            server_name: "fixture".into(),
            resource: url.into(),
            // Email differs from the request; profile differs from the saved grant.
            scopes: legacy_scopes(GOOGLE_EMAIL, "profile"),
            access_token: "fixture-access".into(),
            refresh_token: None,
            expires_at: i64::MAX,
            loopback_registration_id: None,
            refresh_target: Some(McpOAuthRefreshTarget {
                issuer: issuer.into(),
                token_endpoint: token_endpoint.into(),
                client_id: client_id.into(),
            }),
        };
        assert_eq!(target.validate_replacement_record(&record), Ok(()));
        let mut below_floor = record.clone();
        below_floor.scopes.remove(0);
        assert_eq!(
            target.validate_replacement_record(&below_floor),
            Err(OAuthCallbackError::GrantValidation),
            "the response must retain the configured scope",
        );

        let mut narrower = requested.clone();
        narrower.remove(4);
        target.mode = ReadyReauthorizationMode::DiscoveredLegacy(narrower);
        assert_eq!(
            target.validate_replacement_record(&record),
            Err(OAuthCallbackError::GrantValidation),
            "being inside the saved ceiling does not allow exceeding the request",
        );
        target.mode = ReadyReauthorizationMode::DiscoveredLegacy(requested.clone());
        target.predecessor_scopes.remove(4);
        assert_eq!(
            target.validate_replacement_record(&record),
            Err(OAuthCallbackError::GrantValidation),
            "being inside the request does not allow exceeding the saved ceiling",
        );

        required.require_sign_in = true;
        required
            .scopes
            .extend(["email", "profile"].map(str::to_owned));
        let literal = OAuthTokenWrite {
            scopes: requested,
            ..record
        };
        assert!(matches_required_grant(&required, url, &literal));
        for (index, alias) in [(5, GOOGLE_EMAIL), (6, GOOGLE_PROFILE)] {
            let mut aliased = literal.clone();
            aliased.scopes[index] = alias.into();
            assert!(
                !matches_required_grant(&required, url, &aliased),
                "required sign-in must compare {alias} literally even with the legacy opt-in",
            );
        }
    }

    #[test]
    fn ordinary_missing_advertisement_can_omit_scope_but_legacy_replacement_cannot() {
        let empty = std::collections::HashMap::new();
        let advertised = vec!["read,events".to_owned()];
        let ceiling = vec!["read,events".to_owned(), "historical.extra".to_owned()];
        let (scopes, _) = super::super::ordinary_oauth_scopes(None, &empty, advertised, &[]);
        assert_eq!(scopes, ["read,events"]);
        assert!(supported_discovered_request(
            &scopes,
            ReadyReplacementScopeCeiling::Literal(&ceiling),
            &[]
        ));
        let (scopes, _) = super::super::ordinary_oauth_scopes(None, &empty, vec![], &[]);
        assert!(scopes.is_empty());
        let metadata = oauth::AuthServerMetadata {
            issuer: "https://fixture.invalid".into(),
            authorization_endpoint: "https://fixture.invalid/authorize".into(),
            token_endpoint: "https://fixture.invalid/token".into(),
            registration_endpoint: None,
            iss_parameter_supported: false,
        };
        let client = oauth::OAuthRegistrationRecord {
            auth_server: metadata.issuer.clone(),
            client_id: "fixture".into(),
            client_secret: None,
            token_endpoint_auth_method: "none".into(),
            redirect_uri: None,
        };
        let url = oauth::build_authorization_url(
            &metadata,
            &client,
            "https://localhost/callback",
            "state",
            "pkce",
            "https://fixture.invalid/mcp",
            &scopes,
        )
        .unwrap();
        assert!(reqwest::Url::parse(&url)
            .unwrap()
            .query_pairs()
            .all(|(key, _)| key != "scope"));
        assert!(!supported_discovered_request(
            &scopes,
            ReadyReplacementScopeCeiling::Literal(&ceiling),
            &[]
        ));
    }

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
                    login_expired: false,
                    binding,
                    attempt_id: uuid::Uuid::new_v4(),
                    predecessor: McpOAuthGrantId::generate(),
                    mode: ReadyReauthorizationMode::Legacy,
                    predecessor_scopes: vec!["read".into()],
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
