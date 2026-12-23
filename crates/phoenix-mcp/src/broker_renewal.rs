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

#[derive(Default)]
pub(super) struct BrokerRenewals(Mutex<HashMap<String, BrokerFlight>>);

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
        let binding = self
            .bind_connection(&pin.slot)
            .await
            .map_err(|_| Unavailable)?;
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
                    let current = manager
                        .verify_broker_registration(&approved, &current)
                        .await
                        .map_err(|_| NativeEligibilityStoreUnavailable)?;
                    let scopes = manager
                        .broker_predecessor_scope_text(&approved.pin)
                        .await
                        .map_err(|_| NativeEligibilityStoreUnavailable)?;
                    if !current || scopes != expected.scope_text {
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
        verified.connection.epoch = actor
            .handle
            .reconcile_broker_rotation(actor.epoch, verified.pin.grant_id, commit)
            .await?;
        Ok(verified)
    }

    async fn commit_broker_rotation(
        &self,
        verified: &BrokerRenewalBinding,
        saved: &OAuthTokenRecord,
        refresh: super::PendingTokenRefresh,
        stop: &CancellationToken,
    ) -> BrokerReconciliation {
        use BrokerReconciliation::{Install, Preserve, Retire};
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
        let Ok(bearer) = self.oauth.persist_refreshed_token(refresh, None).await else {
            return self.uncommitted_broker_rotation(saved, Unavailable).await;
        };
        if !approved {
            return Retire(Denied);
        }
        if remains_expired {
            return Retire(ReauthRequired);
        }
        if let Err(error) = self.verify_broker_renewal(verified).await {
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
                Install(bearer)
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

    /// Check a renewal binding without network access before opening or using a broker session.
    ///
    /// # Errors
    /// Refuses a replaced/revoked grant, changed connection, or unusable access token.
    pub async fn verify_broker_renewal(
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
