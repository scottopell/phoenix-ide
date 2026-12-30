//! Credential-only renewal for an approved broker acquisition. The broker's
//! independent MCP session is not part of the ordinary supervisor's lifecycle.

use super::supervisor::BrokerReconciliation;
use super::{
    exchange_refresh, matches_required_grant, oauth, required_sign_in, McpClientManager,
    McpConnectionBinding, McpOAuthGrantId, McpServerConfig, NativeDispatchGuard,
    NativeEligibilityStoreUnavailable, NativeOAuthGrantCandidate, NativeSlotPurpose,
    OAuthRegistrationRecord, OAuthTokenRecord, RefreshFailure, RefreshRoute, SupervisorState,
};
use phoenix_time::timer::{sleep_until, Instant};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod flight_tests;

/// The broker's already authorized source. The manager independently checks
/// the live native definition and saved OAuth row before using it.
#[derive(Clone, PartialEq, Eq)]
pub struct BrokerGrantPin {
    pub slot: String,
    pub endpoint: reqwest::Url,
    pub grant_id: McpOAuthGrantId,
    pub scopes: BTreeSet<String>,
}

/// Safe to expose to a broker client; never contains credentials or provider text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerRenewalError {
    Denied,
    ReauthRequired,
    Unavailable,
    Deadline,
}
use BrokerRenewalError::{Deadline, Denied, ReauthRequired, Unavailable};

#[derive(Clone)]
pub(super) struct BrokerRefreshPredecessor {
    pub(super) saved: OAuthTokenRecord,
    pub(super) scope_text: String,
    pub(super) registration: OAuthRegistrationRecord,
}

/// An exact renewal binding to revalidate before opening a broker session.
#[derive(Clone)]
pub struct BrokerRenewalBinding {
    pin: BrokerGrantPin,
    connection: McpConnectionBinding,
    target: super::McpOAuthRefreshTarget,
    registration: OAuthRegistrationRecord,
    loopback_registration_id: Option<i64>,
}

type RenewalResult = Result<BrokerRenewalBinding, BrokerRenewalError>;

#[cfg(feature = "broker-test-support")]
type CompletionGate = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

#[derive(Default)]
pub(super) struct BrokerRenewals(
    Mutex<HashMap<String, BrokerFlight>>,
    #[cfg(feature = "broker-test-support")] Mutex<Option<CompletionGate>>,
);

struct BrokerFlight {
    pin: BrokerGrantPin,
    binding: McpConnectionBinding,
    outcome: watch::Receiver<Option<RenewalResult>>,
    phase: Arc<Mutex<BrokerFlightPhase>>,
}

impl BrokerFlight {
    fn join(
        &self,
        pin: &BrokerGrantPin,
        binding: &McpConnectionBinding,
        deadline: Instant,
    ) -> Result<Option<watch::Receiver<Option<RenewalResult>>>, BrokerRenewalError> {
        let mut phase = self.phase.lock().unwrap();
        phase.close_if_expired();
        if matches!(*phase, BrokerFlightPhase::Closed) {
            return Ok(None);
        }
        if self.pin != *pin
            || self.binding.handle.incarnation != binding.handle.incarnation
            || self.binding.epoch != binding.epoch
        {
            return Err(Unavailable);
        }
        if let BrokerFlightPhase::Unsent(until) = &mut *phase {
            *until = (*until).max(deadline);
        }
        Ok(Some(self.outcome.clone()))
    }
}

enum BrokerFlightPhase {
    Unsent(Instant),
    Admitted,
    Closed,
}

impl BrokerFlightPhase {
    fn close_if_expired(&mut self) {
        if matches!(*self, Self::Unsent(until) if Instant::now() >= until) {
            *self = Self::Closed;
        }
    }

    fn unsent_deadline(&mut self) -> Result<Instant, BrokerRenewalError> {
        self.close_if_expired();
        match *self {
            Self::Unsent(until) => Ok(until),
            Self::Admitted => Err(Unavailable),
            Self::Closed => Err(Deadline),
        }
    }

    fn admit(&mut self, stop: &CancellationToken) -> Result<(), BrokerRenewalError> {
        if stop.is_cancelled() {
            return Err(Unavailable);
        }
        self.unsent_deadline()?;
        *self = Self::Admitted;
        Ok(())
    }
}

impl McpClientManager {
    /// Renew the expired saved grant using only its recorded OAuth target.
    /// An admitted token exchange keeps its owner if the waiting client leaves.
    ///
    /// # Errors
    /// Returns a bounded failure when the exact source is not eligible or the
    /// same grant cannot be renewed. No authorization flow is initiated.
    pub async fn renew_broker_grant(
        self: &Arc<Self>,
        pin: BrokerGrantPin,
        deadline: Instant,
        stop: CancellationToken,
    ) -> RenewalResult {
        let Ok(binding) = self.bind_connection(&pin.slot).await else {
            return Err(self.unready_broker_renewal(&pin).await);
        };
        if !https_target(pin.endpoint.as_str())
            || !matches!(&binding.config, McpServerConfig::Http { url, .. } if url == pin.endpoint.as_str())
        {
            return Err(Denied);
        }
        let mut receive =
            self.start_or_join_broker_renewal(pin, binding, deadline, stop.clone())?;
        tokio::select! {
            biased;
            () = stop.cancelled() => Err(Unavailable),
            () = sleep_until(deadline) => Err(Deadline),
            result = receive.wait_for(Option::is_some) => {
                result.map_err(|_| Unavailable)?.as_ref().ok_or(Unavailable)?.clone()
            }
        }
    }

    async fn unready_broker_renewal(&self, pin: &BrokerGrantPin) -> BrokerRenewalError {
        let saved = self.oauth.store().token(&pin.slot).await;
        if saved.is_ok_and(|saved| {
            saved.is_some_and(|row| {
                row.grant_id == pin.grant_id
                    && row.token.resource == oauth::canonical_resource(pin.endpoint.as_str())
                    && scopes_match(pin, &row.token.scopes)
                    && row.is_expired()
                    && row
                        .token
                        .refresh_token
                        .as_deref()
                        .is_none_or(|token| token.trim().is_empty())
            })
        }) {
            ReauthRequired
        } else {
            Unavailable
        }
    }

    /// Pause a completed renewal before its result is published to flight waiters in a test.
    ///
    /// # Panics
    /// Panics if a previous test gate was left armed.
    #[cfg(feature = "broker-test-support")]
    #[must_use]
    pub fn hold_next_broker_completion_for_test(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, seen) = tokio::sync::oneshot::channel();
        let (resume, wait) = tokio::sync::oneshot::channel();
        assert!(self
            .oauth
            .broker_renewals
            .1
            .lock()
            .unwrap()
            .replace((arrived, wait))
            .is_none());
        (seen, resume)
    }

    fn start_or_join_broker_renewal(
        self: &Arc<Self>,
        pin: BrokerGrantPin,
        binding: McpConnectionBinding,
        deadline: Instant,
        stop: CancellationToken,
    ) -> Result<watch::Receiver<Option<RenewalResult>>, BrokerRenewalError> {
        let mut flights = self.oauth.broker_renewals.0.lock().unwrap();
        if stop.is_cancelled() {
            return Err(Unavailable);
        }
        if Instant::now() >= deadline {
            return Err(Deadline);
        }
        if let Some(active) = flights.get(&pin.slot) {
            if let Some(outcome) = active.join(&pin, &binding, deadline)? {
                return Ok(outcome);
            }
        }
        let (send, receive) = watch::channel(None);
        let phase = Arc::new(Mutex::new(BrokerFlightPhase::Unsent(deadline)));
        flights.insert(
            pin.slot.clone(),
            BrokerFlight {
                pin: pin.clone(),
                binding: binding.clone(),
                outcome: receive.clone(),
                phase: phase.clone(),
            },
        );
        let manager = Arc::clone(self);
        self.spawn_background(async move {
            let slot = pin.slot.clone();
            let result = manager
                .renew_broker_grant_owned(pin, binding, phase.clone(), stop)
                .await;
            #[cfg(feature = "broker-test-support")]
            {
                let gate = manager.oauth.broker_renewals.1.lock().unwrap().take();
                if let Some((arrived, wait)) = gate {
                    if arrived.send(()).is_ok() {
                        let _ = wait.await;
                    }
                }
            }
            let mut flights = manager.oauth.broker_renewals.0.lock().unwrap();
            send.send_replace(Some(result));
            if flights
                .get(&slot)
                .is_some_and(|flight| Arc::ptr_eq(&flight.phase, &phase))
            {
                flights.remove(&slot);
            }
        });
        Ok(receive)
    }

    async fn renew_broker_grant_owned(
        self: &Arc<Self>,
        pin: BrokerGrantPin,
        binding: McpConnectionBinding,
        phase: Arc<Mutex<BrokerFlightPhase>>,
        stop: CancellationToken,
    ) -> RenewalResult {
        let gate = self.oauth.mutation_gate(&pin.slot);
        let _owner = wait_for_mutation_gate(&gate, &phase, &stop).await?;
        let saved = self.broker_renewal_record(&pin, &binding).await?;
        let verified = self.broker_renewal_binding(pin, binding, &saved).await?;
        if !saved.is_expired() {
            return Ok(verified);
        }
        let pin = &verified.pin;
        let binding = &verified.connection;
        let original = BrokerRefreshPredecessor {
            scope_text: self.broker_predecessor_scope_text(pin).await?,
            saved,
            registration: verified.registration.clone(),
        };
        let guard = self.broker_exchange_guard(&verified, &original, phase.clone(), stop.clone());
        let retained = self
            .oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .get(&pin.slot)
            .filter(|response| response.predecessor == pin.grant_id)
            .cloned();
        let mut refreshed = if let Some(retained) = retained {
            let proof = retained.broker.as_ref().ok_or(Unavailable)?;
            if proof.saved != original.saved || proof.scope_text != original.scope_text {
                self.oauth
                    .unpersisted_refresh_tokens
                    .lock()
                    .unwrap()
                    .remove(&pin.slot);
                return Err(Unavailable);
            }
            if proof.registration != verified.registration {
                return Err(Denied);
            }
            phase.lock().unwrap().admit(&stop)?;
            retained
        } else {
            let rotation = exchange_refresh(
                &self.oauth,
                &original.saved,
                RefreshRoute::Pinned {
                    guard: &guard,
                    require_public_client: required_sign_in(&binding.config).is_some(),
                    broker_registration: Some(&verified.registration),
                },
            )
            .await;
            let mut rotation = match rotation {
                Ok(refresh) => refresh,
                Err(RefreshFailure::Rejected(_)) => {
                    // Keep the expired row and durably retire only the rejected
                    // refresh credential, not an unrelated or replaced grant.
                    let mut rejected = original.saved.token.clone();
                    rejected.refresh_token = None;
                    super::PendingTokenRefresh {
                        predecessor: original.saved.grant_id,
                        token: rejected,
                        exact_scope_encoding: true,
                        broker: None,
                    }
                }
                Err(RefreshFailure::Permanent(_))
                    if matches!(*phase.lock().unwrap(), BrokerFlightPhase::Closed) =>
                {
                    return Err(Deadline);
                }
                Err(RefreshFailure::Transient(..) | RefreshFailure::Permanent(_)) => {
                    return Err(Unavailable);
                }
            };
            rotation.broker = Some(original.clone());
            rotation
        };
        if !refreshed.exact_scope_encoding {
            refreshed.token.scopes.clear();
        }
        if !oauth::usable_broker_bearer(&refreshed.token.access_token) {
            refreshed.token.expires_at = original.saved.token.expires_at;
            refreshed.token.scopes.clear();
        }
        self.oauth.retain_refresh(&pin.slot, &refreshed);
        self.publish_broker_renewal(verified, &original.saved, refreshed, &stop)
            .await
    }

    fn broker_exchange_guard(
        self: &Arc<Self>,
        verified: &BrokerRenewalBinding,
        saved: &BrokerRefreshPredecessor,
        phase: Arc<Mutex<BrokerFlightPhase>>,
        stop: CancellationToken,
    ) -> NativeDispatchGuard {
        let manager = Arc::clone(self);
        let approved = Arc::new(verified.clone());
        let expected = Arc::new(saved.clone());
        NativeDispatchGuard {
            grant: verified.pin.grant_id,
            verify: Arc::new(move || {
                let (manager, approved, expected, stop, phase) = (
                    manager.clone(),
                    approved.clone(),
                    expected.clone(),
                    stop.clone(),
                    phase.clone(),
                );
                Box::pin(async move {
                    let current = match manager
                        .broker_renewal_record(&approved.pin, &approved.connection)
                        .await
                    {
                        Ok(current) => current,
                        Err(Unavailable) => return Err(NativeEligibilityStoreUnavailable),
                        Err(Denied | ReauthRequired | Deadline) => return Ok(false),
                    };
                    if current != expected.saved || stop.is_cancelled() {
                        return Ok(false);
                    }
                    // The final admission and disablement share the same per-slot fence.
                    // It ends before the network exchange: later disablement can still block publication.
                    let availability = manager.oauth.ready_availability_gate(&approved.pin.slot);
                    let _available = tokio::select! {
                        biased;
                        () = stop.cancelled() => return Ok(false),
                        owner = availability.lock() => owner,
                    };
                    let still_exact = manager
                        .oauth
                        .store()
                        .broker_predecessor_current(
                            &expected.saved,
                            &expected.scope_text,
                            &expected.registration,
                        )
                        .await
                        .map_err(|_| NativeEligibilityStoreUnavailable)?;
                    if !still_exact
                        || !manager.current_broker_config(&approved)
                        || approved.connection.handle.snapshot().epoch != approved.connection.epoch
                    {
                        return Ok(false);
                    }
                    let admitted = phase.lock().unwrap().admit(&stop).is_ok();
                    Ok(admitted)
                })
            }),
        }
    }

    async fn publish_broker_renewal(
        self: &Arc<Self>,
        mut verified: BrokerRenewalBinding,
        saved: &OAuthTokenRecord,
        refresh: super::PendingTokenRefresh,
        stop: &CancellationToken,
    ) -> RenewalResult {
        let availability = self.oauth.ready_availability_gate(&verified.pin.slot);
        let _available = availability.lock().await;
        let actor = &verified.connection;
        let manager = Arc::clone(self);
        let binding = verified.clone();
        let saved = saved.clone();
        let stop = stop.clone();
        let commit = Box::pin(async move {
            manager
                .commit_broker_rotation(&binding, &saved, refresh, &stop)
                .await
        });
        let epoch = actor
            .handle
            .reconcile_broker_rotation(actor.epoch, verified.pin.grant_id, commit)
            .await;
        if epoch.is_err() {
            let retirement = self
                .oauth
                .unpersisted_refresh_tokens
                .lock()
                .unwrap()
                .get(&verified.pin.slot)
                .filter(|pending| {
                    pending.predecessor == verified.pin.grant_id
                        && pending.token.refresh_token.is_none()
                })
                .cloned();
            if let Some(retirement) = retirement {
                let _ = self
                    .oauth
                    .settle_refreshed_token(
                        retirement,
                        None,
                        oauth::BrokerRotationSettlement::BrokerHandoff,
                    )
                    .await;
            }
        }
        verified.connection.epoch = epoch?;
        Ok(verified)
    }

    async fn commit_broker_rotation(
        self: &Arc<Self>,
        verified: &BrokerRenewalBinding,
        saved: &OAuthTokenRecord,
        refresh: super::PendingTokenRefresh,
        stop: &CancellationToken,
    ) -> BrokerReconciliation {
        use BrokerReconciliation::{Install, Preserve, Retire};
        if refresh.token.refresh_token.is_none() {
            // This only removes the exact spent refresh credential. It cannot
            // grant access, so even disablement or removal intent must not defer it.
            return match self
                .oauth
                .settle_refreshed_token(
                    refresh,
                    None,
                    oauth::BrokerRotationSettlement::BrokerHandoff,
                )
                .await
            {
                Ok(_) => Retire(ReauthRequired),
                Err(_) => self.uncommitted_broker_rotation(saved, Unavailable).await,
            };
        }
        let current = match self
            .broker_renewal_record(&verified.pin, &verified.connection)
            .await
        {
            Ok(current) if current == *saved => current,
            Ok(_) => return Retire(Denied),
            Err(error) => return self.uncommitted_broker_rotation(saved, error).await,
        };
        match self.verify_broker_registration(verified, &current).await {
            Ok(true) => {}
            Ok(false) => return Preserve(Denied),
            Err(error) => return Preserve(error),
        }
        let pin = &verified.pin;
        let approved = scopes_match(pin, &refresh.token.scopes)
            && required_sign_in(&verified.connection.config).is_none_or(|required| {
                matches_required_grant(required, pin.endpoint.as_str(), &refresh.token)
            });
        let remains_expired = refresh.token.expires_at <= phoenix_time::utc_now().timestamp();
        let Ok(bearer) = self
            .oauth
            .settle_refreshed_token(
                refresh,
                None,
                oauth::BrokerRotationSettlement::BrokerHandoff,
            )
            .await
        else {
            return self.uncommitted_broker_rotation(saved, Unavailable).await;
        };
        if !approved {
            return Retire(Denied);
        }
        if remains_expired {
            return Retire(ReauthRequired);
        }
        if let Err(error) = self.verify_broker_candidate(verified).await {
            return Retire(error);
        }
        match self.oauth.store().token(&pin.slot).await {
            Ok(Some(latest))
                if latest.grant_id == bearer.grant_id
                    && latest.token.access_token == bearer.access_token
                    && Some(latest.token.expires_at) == bearer.expires_at
                    && scopes_match(pin, &latest.token.scopes)
                    && !stop.is_cancelled() =>
            {
                let binding = verified.clone();
                let manager = Arc::clone(self);
                let stop = stop.clone();
                Install {
                    bearer,
                    publish: Box::pin(async move {
                        if latest.is_expired()
                            || stop.is_cancelled()
                            || !manager.current_broker_config(&binding)
                        {
                            return Ok(false);
                        }
                        let store = manager.oauth.store();
                        if !store
                            .accept_broker_rotation(&latest, &binding.registration)
                            .await?
                        {
                            return Ok(false);
                        }
                        // The exact durable CAS is acceptance, not a tentative publication.
                        // A later change can still retire this actor; subsequent reads must
                        // prove the saved registration and a live installation independently.
                        Ok(!latest.is_expired()
                            && !stop.is_cancelled()
                            && manager.current_broker_config(&binding))
                    }),
                }
            }
            Ok(_) | Err(_) => Retire(Unavailable),
        }
    }

    async fn uncommitted_broker_rotation(
        &self,
        saved: &OAuthTokenRecord,
        error: BrokerRenewalError,
    ) -> BrokerReconciliation {
        match self.oauth.store().token(&saved.token.server_name).await {
            Ok(Some(current)) if current == *saved => BrokerReconciliation::Preserve(error),
            Ok(_) | Err(_) => BrokerReconciliation::Retire(error),
        }
    }

    /// Resolve live authority for a stored bearer whose publisher was the broker manager.
    ///
    /// # Errors
    /// Refuses a missing, changed, or untrusted native connection.
    pub async fn broker_published_binding(&self, pin: BrokerGrantPin) -> RenewalResult {
        let connection = self
            .bind_connection(&pin.slot)
            .await
            .map_err(|_| Unavailable)?;
        if !matches!(&connection.config, McpServerConfig::Http { url, .. } if url == pin.endpoint.as_str())
        {
            return Err(Denied);
        }
        let current = self.broker_renewal_record(&pin, &connection).await?;
        self.broker_renewal_binding(pin, connection, &current).await
    }

    /// Compare the readable, published rotation with the exact session bearer and live binding.
    ///
    /// # Errors
    /// Refuses an unaccepted rotation, a changed credential or binding, or a revoked grant.
    pub async fn verify_broker_renewal(
        &self,
        binding: &BrokerRenewalBinding,
        session_bearer: Option<&str>,
    ) -> Result<(), BrokerRenewalError> {
        let current = self
            .broker_renewal_record(&binding.pin, &binding.connection)
            .await?;
        if current.is_expired() || !oauth::usable_broker_bearer(&current.token.access_token) {
            return Err(ReauthRequired);
        }
        if session_bearer.is_some_and(|bearer| bearer != current.token.access_token) {
            return Err(Unavailable);
        }
        if current.token.refresh_target.as_ref() != Some(&binding.target)
            || current.token.loopback_registration_id != binding.loopback_registration_id
        {
            return Err(Denied);
        }
        // Keep the actor identity stable across the final SQLite proof of both row and registration.
        let servers = self.servers.read().await;
        let handle = servers
            .get(&binding.pin.slot)
            .filter(|handle| handle.same_actor(&binding.connection.handle))
            .ok_or(Denied)?;
        if !self
            .oauth
            .store()
            .approved_broker_rotation_current(&current, &binding.registration)
            .await
            .map_err(|_| Unavailable)?
        {
            return Err(Denied);
        }
        self.verify_serving_broker_binding(binding, handle, &current)
    }

    fn verify_serving_broker_binding(
        &self,
        binding: &BrokerRenewalBinding,
        handle: &super::SupervisorHandle,
        current: &OAuthTokenRecord,
    ) -> Result<(), BrokerRenewalError> {
        // Re-open the bounded native definition after the last database await. Do not interleave
        // another awaited read between this binding decision and handing admission to the caller.
        if !self.current_broker_config(binding) {
            return Err(Denied);
        }
        let snapshot = handle.snapshot();
        if snapshot.epoch != binding.connection.epoch
            || snapshot.config != binding.connection.config
            || !snapshot.source.trusted_native()
            || snapshot.pending_oauth_url.is_some()
            || self
                .oauth
                .pending
                .lock()
                .unwrap()
                .contains_key(&binding.pin.slot)
        {
            return Err(Denied);
        }
        if matches!(snapshot.state, SupervisorState::Ready(server) if server.is_alive()
        && server.oauth_bearer.read().unwrap().as_ref().is_some_and(|installed| {
            !installed.suspended && !installed.rejected && installed.grant_id == current.grant_id
                && installed.access_token == current.token.access_token
                && installed.is_unexpired()
        })) {
            Ok(())
        } else {
            Err(Unavailable)
        }
    }

    fn current_broker_config(&self, binding: &BrokerRenewalBinding) -> bool {
        let reader = self.native_oauth_config_reader.read().unwrap().clone();
        reader.and_then(|read| read()).is_some_and(|configs| {
            configs.get(&binding.pin.slot) == Some(&binding.connection.config)
        })
    }

    async fn verify_broker_candidate(
        &self,
        binding: &BrokerRenewalBinding,
    ) -> Result<(), BrokerRenewalError> {
        let current = self
            .broker_renewal_record(&binding.pin, &binding.connection)
            .await?;
        if current.is_expired() || !oauth::usable_broker_bearer(&current.token.access_token) {
            return Err(ReauthRequired);
        }
        if !self.verify_broker_registration(binding, &current).await? {
            return Err(Denied);
        }
        Ok(())
    }

    async fn broker_renewal_binding(
        &self,
        pin: BrokerGrantPin,
        connection: McpConnectionBinding,
        saved: &OAuthTokenRecord,
    ) -> RenewalResult {
        let target = saved.token.refresh_target.clone().ok_or(ReauthRequired)?;
        let registration = self
            .broker_registration(saved)
            .await?
            .ok_or(ReauthRequired)?;
        if required_sign_in(&connection.config).is_some() && !super::public_client(&registration) {
            return Err(ReauthRequired);
        }
        Ok(BrokerRenewalBinding {
            pin,
            connection,
            target,
            registration,
            loopback_registration_id: saved.token.loopback_registration_id,
        })
    }

    async fn broker_registration(
        &self,
        saved: &OAuthTokenRecord,
    ) -> Result<Option<OAuthRegistrationRecord>, BrokerRenewalError> {
        let target = saved.token.refresh_target.as_ref().ok_or(ReauthRequired)?;
        let store = self.oauth.store();
        let result = if let Some(id) = saved.token.loopback_registration_id {
            store
                .loopback_registration_by_id(id)
                .await
                .map(|row| Some(row.credentials))
        } else {
            store.registration(&target.issuer).await
        }
        .map_err(|_| Unavailable)?;
        Ok(result
            .filter(|reg| reg.auth_server == target.issuer && reg.client_id == target.client_id))
    }

    async fn verify_broker_registration(
        &self,
        binding: &BrokerRenewalBinding,
        saved: &OAuthTokenRecord,
    ) -> Result<bool, BrokerRenewalError> {
        Ok(saved.token.refresh_target.as_ref() == Some(&binding.target)
            && saved.token.loopback_registration_id == binding.loopback_registration_id
            && self.broker_registration(saved).await?.as_ref() == Some(&binding.registration))
    }

    async fn broker_predecessor_scope_text(
        &self,
        pin: &BrokerGrantPin,
    ) -> Result<String, BrokerRenewalError> {
        let raw = self
            .oauth
            .store()
            .broker_scope_predecessor(&pin.slot, pin.grant_id)
            .await
            .map_err(|_| Unavailable)?
            .ok_or(Denied)?;
        if raw
            .split(' ')
            .filter(|scope| !scope.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .eq(pin.scopes.iter().map(String::as_str))
        {
            Ok(raw)
        } else {
            Err(Denied)
        }
    }

    async fn broker_renewal_record(
        &self,
        pin: &BrokerGrantPin,
        binding: &McpConnectionBinding,
    ) -> Result<OAuthTokenRecord, BrokerRenewalError> {
        let saved = self
            .oauth
            .store()
            .token(&pin.slot)
            .await
            .map_err(|_| Unavailable)?
            .ok_or(ReauthRequired)?;
        if saved.grant_id != pin.grant_id
            || saved.token.resource != oauth::canonical_resource(pin.endpoint.as_str())
            || !scopes_match(pin, &saved.token.scopes)
            || saved.token.gmail_desktop_binding.is_some()
        {
            return Err(Denied);
        }
        if saved.is_expired()
            && saved
                .token
                .refresh_token
                .as_deref()
                .is_none_or(|token| token.trim().is_empty())
        {
            return Err(ReauthRequired);
        }
        let target = saved.token.refresh_target.as_ref().ok_or(ReauthRequired)?;
        if !https_target(&target.issuer) || !https_target(&target.token_endpoint) {
            return Err(ReauthRequired);
        }
        let current = self
            .native_slot_access()
            .current_candidate_checked(
                &pin.slot,
                &binding.config,
                binding.handle.incarnation,
                binding.epoch,
                NativeSlotPurpose::Dispatch,
                super::NativeGrantAudience::Named,
            )
            .await
            .map_err(|_| Unavailable)?
            .ok_or(Denied)?;
        let (candidate, snapshot) = current;
        let SupervisorState::Ready(server) = snapshot.state else {
            return Err(Unavailable);
        };
        if candidate != NativeOAuthGrantCandidate::RefreshBound(pin.grant_id)
            || server.installed_grant() != Some(pin.grant_id)
            || !server.is_alive()
            || self.disabled_servers.read().await.contains(&pin.slot)
            || self.oauth.pending.lock().unwrap().contains_key(&pin.slot)
        {
            return Err(Denied);
        }
        Ok(saved)
    }
}

async fn wait_for_mutation_gate<'a>(
    gate: &'a tokio::sync::Mutex<()>,
    phase: &Mutex<BrokerFlightPhase>,
    stop: &CancellationToken,
) -> Result<tokio::sync::MutexGuard<'a, ()>, BrokerRenewalError> {
    let wait = gate.lock();
    tokio::pin!(wait);
    loop {
        let until = phase.lock().unwrap().unsent_deadline()?;
        tokio::select! {
            biased;
            () = stop.cancelled() => return Err(Unavailable),
            () = sleep_until(until) => {},
            owner = &mut wait => {
                phase.lock().unwrap().unsent_deadline()?;
                return Ok(owner);
            }
        }
    }
}

fn scopes_match(pin: &BrokerGrantPin, saved: &[String]) -> bool {
    !pin.scopes.is_empty()
        && saved
            .iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .eq(pin.scopes.iter())
}

fn https_target(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    })
}
