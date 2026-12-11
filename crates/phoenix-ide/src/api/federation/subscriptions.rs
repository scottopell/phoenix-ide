use super::{append_bounded_response_chunk, remote_query_client, FederationClientError};
use crate::{
    api::{
        auth::{FederationOwnerAuthenticated, PeerAuthenticated},
        AppState,
    },
    runtime::RuntimeManager,
};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use futures::StreamExt;
use phoenix_core::domain::{
    federation_subscription::{
        EventProfile, SubscriptionAuthorization, SubscriptionCursor, SubscriptionDelivery,
        SubscriptionEnd, SubscriptionEventBody, SubscriptionEventDelivery, SubscriptionEventReplay,
        SubscriptionReference, SubscriptionReplay, SubscriptionSnapshot, SubscriptionState,
        REPLAY_BATCH, TERMINAL_EVIDENCE_LIFETIME_US,
    },
    instance_identity::{InstanceId, InstanceSelector},
    product_conversation::ProductConversationId,
};
use phoenix_db::federation_subscriptions::{
    RemoteAuthorizationRequest, RemoteNotification, RemoteNotificationDisposition,
    RemoteSuppressionReason,
};
use phoenix_db::{federation_subscriptions::RemoteSubscription, Database};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

pub const REQUEST_BYTES: usize = 8 * 1024;
pub(crate) const RESPONSE_BYTES: usize = 64 * 1024;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionOperation {
    Create,
    Replay { after: SubscriptionCursor },
    Authorize { delivery: SubscriptionDelivery },
    Unsubscribe,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionRequest {
    pub caller_instance_id: InstanceId,
    pub reference: SubscriptionReference,
    pub subscription_id: Uuid,
    pub operation: SubscriptionOperation,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionResult {
    Created {
        snapshot: SubscriptionSnapshot,
    },
    Replay {
        replay: SubscriptionReplay,
    },
    Authorization {
        authorization: SubscriptionAuthorization,
        navigation: Option<SubscriptionNavigation>,
    },
    Unsubscribed,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionResponse {
    pub caller_instance_id: InstanceId,
    pub reference: SubscriptionReference,
    pub subscription_id: Uuid,
    pub result: SubscriptionResult,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionNavigation {
    pub stable_path: String,
    pub source_path: String,
}

/// Operations on the `terminal_and_waits_v2` endpoints. Unsubscribe stays on the shared v1 route.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionV2Operation {
    Create,
    Replay { after: SubscriptionCursor },
    Authorize { delivery: SubscriptionEventDelivery },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionV2Request {
    pub caller_instance_id: InstanceId,
    pub reference: SubscriptionReference,
    pub subscription_id: Uuid,
    pub operation: SubscriptionV2Operation,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionV2Result {
    Created {
        snapshot: SubscriptionSnapshot,
    },
    Replay {
        replay: SubscriptionEventReplay,
    },
    Authorization {
        authorization: SubscriptionAuthorization,
        navigation: Option<SubscriptionNavigation>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionV2Response {
    pub caller_instance_id: InstanceId,
    pub reference: SubscriptionReference,
    pub subscription_id: Uuid,
    pub result: SubscriptionV2Result,
}

impl From<SubscriptionOperation> for Option<SubscriptionV2Operation> {
    fn from(operation: SubscriptionOperation) -> Self {
        Some(match operation {
            SubscriptionOperation::Create => SubscriptionV2Operation::Create,
            SubscriptionOperation::Replay { after } => SubscriptionV2Operation::Replay { after },
            SubscriptionOperation::Authorize { delivery } => SubscriptionV2Operation::Authorize {
                delivery: delivery.into(),
            },
            SubscriptionOperation::Unsubscribe => return None,
        })
    }
}
impl TryFrom<SubscriptionV2Operation> for SubscriptionOperation {
    type Error = &'static str;
    fn try_from(operation: SubscriptionV2Operation) -> Result<Self, Self::Error> {
        Ok(match operation {
            SubscriptionV2Operation::Create => Self::Create,
            SubscriptionV2Operation::Replay { after } => Self::Replay { after },
            SubscriptionV2Operation::Authorize { delivery } => Self::Authorize {
                delivery: delivery.try_into()?,
            },
        })
    }
}
impl From<SubscriptionResult> for Option<SubscriptionV2Result> {
    fn from(result: SubscriptionResult) -> Self {
        Some(match result {
            SubscriptionResult::Created { snapshot } => SubscriptionV2Result::Created { snapshot },
            SubscriptionResult::Replay { replay } => SubscriptionV2Result::Replay {
                replay: replay.into(),
            },
            SubscriptionResult::Authorization {
                authorization,
                navigation,
            } => SubscriptionV2Result::Authorization {
                authorization,
                navigation,
            },
            SubscriptionResult::Unsubscribed => return None,
        })
    }
}
impl TryFrom<SubscriptionV2Result> for SubscriptionResult {
    type Error = &'static str;
    fn try_from(result: SubscriptionV2Result) -> Result<Self, Self::Error> {
        Ok(match result {
            SubscriptionV2Result::Created { snapshot } => Self::Created { snapshot },
            SubscriptionV2Result::Replay { replay } => Self::Replay {
                replay: replay.try_into()?,
            },
            SubscriptionV2Result::Authorization {
                authorization,
                navigation,
            } => Self::Authorization {
                authorization,
                navigation,
            },
        })
    }
}

fn rejected(status: StatusCode) -> Response {
    (
        status,
        Json(serde_json::json!({
            "error": "subscription request unavailable or invalid",
        })),
    )
        .into_response()
}

fn domain_rejection(error: &phoenix_db::DbError) -> Response {
    tracing::debug!(%error, "federation subscription rejected");
    if matches!(error, phoenix_db::DbError::FederationSendAuthorityInactive) {
        rejected(StatusCode::FORBIDDEN)
    } else {
        rejected(StatusCode::CONFLICT)
    }
}

fn admissible_request(
    peer: &PeerAuthenticated,
    destination: InstanceId,
    caller: InstanceId,
    reference: &SubscriptionReference,
) -> bool {
    caller == peer.caller_instance_id
        && reference.instance_id == destination
        && reference.product_conversation_id.as_str().len() <= 1024
}

/// Apply one create/replay/authorize operation under the endpoint's event profile.
async fn apply_event_operation(
    peer: &PeerAuthenticated,
    state: &AppState,
    reference: &SubscriptionReference,
    subscription_id: Uuid,
    operation: SubscriptionV2Operation,
    profile: EventProfile,
) -> Result<SubscriptionV2Result, phoenix_db::DbError> {
    let product = &reference.product_conversation_id;
    let now = phoenix_time::utc_now().timestamp_micros();
    match operation {
        SubscriptionV2Operation::Create => state
            .db
            .create_federation_subscription(
                &peer.send_authority,
                subscription_id,
                product,
                profile,
                now,
            )
            .await
            .map(|snapshot| SubscriptionV2Result::Created { snapshot }),
        SubscriptionV2Operation::Replay { after } => state
            .db
            .replay_federation_subscription(
                &peer.send_authority,
                subscription_id,
                product,
                profile,
                after,
                now,
            )
            .await
            .map(|replay| SubscriptionV2Result::Replay { replay }),
        SubscriptionV2Operation::Authorize { delivery } => {
            let authorization = state
                .db
                .authorize_federation_delivery(
                    &peer.send_authority,
                    subscription_id,
                    product,
                    profile,
                    &delivery,
                    now,
                )
                .await?;
            let navigation =
                if matches!(authorization, SubscriptionAuthorization::Authorized { .. }) {
                    let transcript = match &delivery {
                        SubscriptionEventDelivery::Fact { fact } => &fact.source_transcript_id,
                        SubscriptionEventDelivery::Gap { gap } => &gap.snapshot.transcript_id,
                    };
                    let aggregate = state.db.get_ordinary_product_conversation(product).await?;
                    Some(SubscriptionNavigation {
                        stable_path: crate::api::product_conversations::canonical_route(&aggregate),
                        source_path: crate::api::product_conversations::exact_transcript_route(
                            transcript,
                        ),
                    })
                } else {
                    None
                };
            Ok(SubscriptionV2Result::Authorization {
                authorization,
                navigation,
            })
        }
    }
}

async fn apply(
    peer: PeerAuthenticated,
    state: AppState,
    request: SubscriptionRequest,
    operation: &'static str,
) -> Response {
    let Ok(destination) = state.db.instance_id().await else {
        return rejected(StatusCode::INTERNAL_SERVER_ERROR);
    };
    if !admissible_request(
        &peer,
        destination,
        request.caller_instance_id,
        &request.reference,
    ) {
        return rejected(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let routed = matches!(
        (&request.operation, operation),
        (SubscriptionOperation::Create, "create")
            | (SubscriptionOperation::Replay { .. }, "replay")
            | (SubscriptionOperation::Authorize { .. }, "authorize")
            | (SubscriptionOperation::Unsubscribe, "unsubscribe")
    );
    if !routed {
        return rejected(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let result = match Option::<SubscriptionV2Operation>::from(request.operation) {
        None => state
            .db
            .unsubscribe_federation_subscription(
                &peer.send_authority,
                request.subscription_id,
                &request.reference.product_conversation_id,
            )
            .await
            .map(|()| SubscriptionResult::Unsubscribed),
        Some(operation) => match apply_event_operation(
            &peer,
            &state,
            &request.reference,
            request.subscription_id,
            operation,
            EventProfile::TerminalV1,
        )
        .await
        {
            Ok(result) => match SubscriptionResult::try_from(result) {
                Ok(result) => Ok(result),
                Err(error) => {
                    tracing::debug!(error, "v2 event cannot cross the frozen v1 shape");
                    return rejected(StatusCode::CONFLICT);
                }
            },
            Err(error) => Err(error),
        },
    };
    match result {
        Ok(result) => Json(SubscriptionResponse {
            caller_instance_id: peer.caller_instance_id,
            reference: request.reference,
            subscription_id: request.subscription_id,
            result,
        })
        .into_response(),
        Err(error) => domain_rejection(&error),
    }
}
pub async fn create(
    peer: PeerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<SubscriptionRequest>,
) -> Response {
    apply(peer, state, request, "create").await
}
pub async fn replay(
    peer: PeerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<SubscriptionRequest>,
) -> Response {
    apply(peer, state, request, "replay").await
}
pub async fn authorize(
    peer: PeerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<SubscriptionRequest>,
) -> Response {
    apply(peer, state, request, "authorize").await
}
pub async fn unsubscribe(
    peer: PeerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<SubscriptionRequest>,
) -> Response {
    apply(peer, state, request, "unsubscribe").await
}

/// Domain failures on v2 routes map to 403/409/422/500, never 404/405: those two statuses are
/// reserved for "route absent", which consumers read as a v1-only producer.
async fn apply_v2(
    peer: PeerAuthenticated,
    state: AppState,
    request: SubscriptionV2Request,
    operation: &'static str,
) -> Response {
    let Ok(destination) = state.db.instance_id().await else {
        return rejected(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let routed = matches!(
        (&request.operation, operation),
        (SubscriptionV2Operation::Create, "create")
            | (SubscriptionV2Operation::Replay { .. }, "replay")
            | (SubscriptionV2Operation::Authorize { .. }, "authorize")
    );
    if !routed
        || !admissible_request(
            &peer,
            destination,
            request.caller_instance_id,
            &request.reference,
        )
    {
        return rejected(StatusCode::UNPROCESSABLE_ENTITY);
    }
    match apply_event_operation(
        &peer,
        &state,
        &request.reference,
        request.subscription_id,
        request.operation,
        EventProfile::TerminalAndWaitsV2,
    )
    .await
    {
        Ok(result) => Json(SubscriptionV2Response {
            caller_instance_id: peer.caller_instance_id,
            reference: request.reference,
            subscription_id: request.subscription_id,
            result,
        })
        .into_response(),
        Err(error) => domain_rejection(&error),
    }
}
pub async fn create_v2(
    peer: PeerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<SubscriptionV2Request>,
) -> Response {
    apply_v2(peer, state, request, "create").await
}
pub async fn replay_v2(
    peer: PeerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<SubscriptionV2Request>,
) -> Response {
    apply_v2(peer, state, request, "replay").await
}
pub async fn authorize_v2(
    peer: PeerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<SubscriptionV2Request>,
) -> Response {
    apply_v2(peer, state, request, "authorize").await
}

fn mismatch() -> FederationClientError {
    FederationClientError::RemoteRejected(
        "subscription response identity, shape or order mismatch".into(),
    )
}
fn valid_gap(gap: &phoenix_core::domain::federation_subscription::SubscriptionGap) -> bool {
    gap.last_produced > gap.last_acknowledged
        && gap.failed_at_us >= 0
        && gap.failed_at_us.checked_add(TERMINAL_EVIDENCE_LIFETIME_US)
            == Some(gap.terminal_evidence_expires_at_us)
        && gap.snapshot.transcript_id.as_str().len() <= 1024
}

fn valid_body(body: &SubscriptionEventBody) -> bool {
    let id = body.occurrence_id();
    !id.is_empty()
        && id.len() <= 1024
        && match body {
            SubscriptionEventBody::Terminal { occurrence, .. } => {
                i64::try_from(occurrence.generation).is_ok()
            }
            SubscriptionEventBody::TaskApprovalWait { .. }
            | SubscriptionEventBody::QuestionWait { .. } => true,
        }
}

fn valid_event(event: &phoenix_core::domain::federation_subscription::SubscriptionEvent) -> bool {
    event.source_transcript_id.as_str().len() <= 1024
        && event.occurred_at_us >= 0
        && valid_body(&event.body)
}

fn valid_delivery(delivery: &SubscriptionEventDelivery) -> bool {
    if delivery.bounds().is_err() {
        return false;
    }
    match delivery {
        SubscriptionEventDelivery::Fact { fact } => valid_event(fact),
        SubscriptionEventDelivery::Gap { gap } => valid_gap(gap),
    }
}

/// Validate a result against the operation that requested it, whatever the wire version.
fn validate_event_result(
    operation: &SubscriptionV2Operation,
    result: &SubscriptionV2Result,
) -> Result<(), FederationClientError> {
    match (operation, result) {
        (SubscriptionV2Operation::Create, SubscriptionV2Result::Created { snapshot })
            if snapshot.transcript_id.as_str().len() <= 1024 =>
        {
            Ok(())
        }
        (
            SubscriptionV2Operation::Authorize { delivery },
            SubscriptionV2Result::Authorization {
                authorization,
                navigation,
            },
        ) => {
            if !valid_delivery(delivery) {
                return Err(mismatch());
            }
            match (authorization, navigation) {
                (SubscriptionAuthorization::Authorized { .. }, Some(navigation)) => {
                    let transcript = match delivery {
                        SubscriptionEventDelivery::Fact { fact } => &fact.source_transcript_id,
                        SubscriptionEventDelivery::Gap { gap } => &gap.snapshot.transcript_id,
                    };
                    if !crate::api::product_conversations::canonical_product_route_shape(
                        &navigation.stable_path,
                    ) || navigation.source_path
                        != crate::api::product_conversations::exact_transcript_route(transcript)
                    {
                        return Err(mismatch());
                    }
                    Ok(())
                }
                (
                    SubscriptionAuthorization::Rejected { .. } | SubscriptionAuthorization::Refresh,
                    None,
                ) => Ok(()),
                (SubscriptionAuthorization::EvidenceExpired, None)
                    if matches!(delivery, SubscriptionEventDelivery::Fact { .. }) =>
                {
                    Ok(())
                }
                (
                    SubscriptionAuthorization::Authorized { .. }
                    | SubscriptionAuthorization::EvidenceExpired,
                    None,
                )
                | (
                    SubscriptionAuthorization::Rejected { .. }
                    | SubscriptionAuthorization::Refresh
                    | SubscriptionAuthorization::EvidenceExpired,
                    Some(_),
                ) => Err(mismatch()),
            }
        }
        (SubscriptionV2Operation::Replay { after }, SubscriptionV2Result::Replay { replay }) => {
            match replay {
                SubscriptionEventReplay::Ended { .. } => Ok(()),
                SubscriptionEventReplay::Gap { gap }
                    if *after >= gap.last_acknowledged
                        && *after <= gap.last_produced
                        && valid_gap(gap) =>
                {
                    Ok(())
                }
                SubscriptionEventReplay::Facts { events } if events.len() <= REPLAY_BATCH => {
                    let mut previous = after.get();
                    let mut seen = std::collections::HashSet::new();
                    for event in events {
                        if previous.checked_add(1) != Some(event.sequence.get())
                            || !valid_event(event)
                            || !seen.insert(event.event_id)
                        {
                            return Err(mismatch());
                        }
                        previous = event.sequence.get();
                    }
                    Ok(())
                }
                SubscriptionEventReplay::Facts { .. } | SubscriptionEventReplay::Gap { .. } => {
                    Err(mismatch())
                }
            }
        }
        _ => Err(mismatch()),
    }
}

fn validate_response(
    request: &SubscriptionRequest,
    response: &SubscriptionResponse,
) -> Result<(), FederationClientError> {
    if response.caller_instance_id != request.caller_instance_id
        || response.reference != request.reference
        || response.subscription_id != request.subscription_id
    {
        return Err(mismatch());
    }
    let operation = Option::<SubscriptionV2Operation>::from(request.operation.clone());
    let result = Option::<SubscriptionV2Result>::from(response.result.clone());
    match (operation, result) {
        (None, None) => Ok(()),
        (Some(operation), Some(result)) => validate_event_result(&operation, &result),
        _ => Err(mismatch()),
    }
}

fn validate_v2_response(
    request: &SubscriptionV2Request,
    response: &SubscriptionV2Response,
) -> Result<(), FederationClientError> {
    if response.caller_instance_id != request.caller_instance_id
        || response.reference != request.reference
        || response.subscription_id != request.subscription_id
    {
        return Err(mismatch());
    }
    validate_event_result(&request.operation, &response.result)
}

/// A peer HTTP exchange that failed before a body could be accepted.
enum PeerExchangeError {
    Status(reqwest::StatusCode),
    Client(FederationClientError),
}
impl From<FederationClientError> for PeerExchangeError {
    fn from(error: FederationClientError) -> Self {
        Self::Client(error)
    }
}
impl From<PeerExchangeError> for FederationClientError {
    fn from(error: PeerExchangeError) -> Self {
        match error {
            PeerExchangeError::Status(status) => {
                Self::RemoteRejected(format!("subscription HTTP {}", status.as_u16()))
            }
            PeerExchangeError::Client(error) => error,
        }
    }
}

/// Only an absent route means "this producer predates v2"; every other status is a failure.
fn v2_route_absent(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
}

async fn exchange<Req: Serialize, Resp: DeserializeOwned>(
    resolved: &super::ResolvedPeer,
    instance_id: InstanceId,
    path: &str,
    request: &Req,
    timeout: std::time::Duration,
) -> Result<Resp, PeerExchangeError> {
    let peer = resolved.connection();
    if peer.peer_instance_id != instance_id {
        return Err(mismatch().into());
    }
    let endpoint = peer
        .base_url
        .navigation_url(path)
        .map_err(FederationClientError::from)?;
    let response = remote_query_client(resolved.federation, &peer.tls_trust)?
        .post(endpoint.as_url().clone())
        .timeout(timeout)
        .bearer_auth(peer.bearer_credential.expose())
        .json(request)
        .send()
        .await
        .map_err(FederationClientError::from)?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(FederationClientError::SubscriptionAuthenticationRejected.into());
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        append_bounded_response_chunk(
            &mut bytes,
            &chunk.map_err(FederationClientError::from)?,
            RESPONSE_BYTES,
        )?;
    }
    if !status.is_success() {
        return Err(PeerExchangeError::Status(status));
    }
    Ok(serde_json::from_slice(&bytes).map_err(FederationClientError::from)?)
}

pub(crate) async fn request_peer(
    peer: &super::ResolvedPeer,
    request: &SubscriptionRequest,
) -> Result<SubscriptionResponse, FederationClientError> {
    request_peer_with_timeout(peer, request, std::time::Duration::from_secs(5)).await
}

pub(crate) async fn request_peer_with_timeout(
    resolved: &super::ResolvedPeer,
    request: &SubscriptionRequest,
    timeout: std::time::Duration,
) -> Result<SubscriptionResponse, FederationClientError> {
    if request.reference.product_conversation_id.as_str().len() > 1024 {
        return Err(mismatch());
    }
    let suffix = match request.operation {
        SubscriptionOperation::Create => "create",
        SubscriptionOperation::Replay { .. } => "replay",
        SubscriptionOperation::Authorize { .. } => "authorize",
        SubscriptionOperation::Unsubscribe => "unsubscribe",
    };
    let response: SubscriptionResponse = exchange(
        resolved,
        request.reference.instance_id,
        &format!("/api/federation/peer/subscriptions/{suffix}"),
        request,
        timeout,
    )
    .await?;
    validate_response(request, &response)?;
    Ok(response)
}

async fn exchange_v2(
    resolved: &super::ResolvedPeer,
    request: &SubscriptionV2Request,
) -> Result<SubscriptionV2Response, PeerExchangeError> {
    if request.reference.product_conversation_id.as_str().len() > 1024 {
        return Err(mismatch().into());
    }
    let suffix = match request.operation {
        SubscriptionV2Operation::Create => "create",
        SubscriptionV2Operation::Replay { .. } => "replay",
        SubscriptionV2Operation::Authorize { .. } => "authorize",
    };
    let response: SubscriptionV2Response = exchange(
        resolved,
        request.reference.instance_id,
        &format!("/api/federation/peer/subscriptions/v2/{suffix}"),
        request,
        std::time::Duration::from_secs(5),
    )
    .await?;
    validate_v2_response(request, &response)?;
    Ok(response)
}

/// Send an event operation over the endpoints of `profile`, answering in v2 shapes.
pub(crate) async fn request_peer_profile(
    resolved: &super::ResolvedPeer,
    profile: EventProfile,
    request: &SubscriptionV2Request,
) -> Result<SubscriptionV2Result, FederationClientError> {
    match profile {
        EventProfile::TerminalAndWaitsV2 => Ok(exchange_v2(resolved, request).await?.result),
        EventProfile::TerminalV1 => {
            let operation = SubscriptionOperation::try_from(request.operation.clone())
                .map_err(|_| mismatch())?;
            let response = request_peer(
                resolved,
                &SubscriptionRequest {
                    caller_instance_id: request.caller_instance_id,
                    reference: request.reference.clone(),
                    subscription_id: request.subscription_id,
                    operation,
                },
            )
            .await?;
            Option::<SubscriptionV2Result>::from(response.result).ok_or_else(mismatch)
        }
    }
}

/// Create under the retry identity's bound profile. A `terminal_and_waits_v2` identity whose
/// peer lacks the v2 route is durably rebound to `terminal_v1` before the v1 create, so a lost
/// v1 response is retried through v1 at the same peer and UUID.
async fn negotiate_create(
    db: &Database,
    resolved: &super::ResolvedPeer,
    profile: EventProfile,
    request: &SubscriptionV2Request,
) -> Result<(SubscriptionSnapshot, EventProfile), FederationClientError> {
    let profile = match profile {
        EventProfile::TerminalV1 => EventProfile::TerminalV1,
        EventProfile::TerminalAndWaitsV2 => match exchange_v2(resolved, request).await {
            Ok(response) => {
                let SubscriptionV2Result::Created { snapshot } = response.result else {
                    return Err(mismatch());
                };
                return Ok((snapshot, EventProfile::TerminalAndWaitsV2));
            }
            Err(PeerExchangeError::Status(status)) if v2_route_absent(status) => {
                db.rebind_unenrolled_remote_subscription_to_v1(
                    &request.reference,
                    request.subscription_id,
                )
                .await?;
                EventProfile::TerminalV1
            }
            Err(error) => return Err(error.into()),
        },
    };
    match request_peer_profile(resolved, profile, request).await? {
        SubscriptionV2Result::Created { snapshot } => Ok((snapshot, profile)),
        SubscriptionV2Result::Replay { .. } | SubscriptionV2Result::Authorization { .. } => {
            Err(mismatch())
        }
    }
}

#[derive(Serialize)]
struct SubscriptionNotificationLiteral<'a, D> {
    reference: &'a SubscriptionReference,
    subscription_id: Uuid,
    delivery: &'a D,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(crate) struct RemoteWatchReceipt {
    #[serde(flatten)]
    pub subscription: RemoteSubscription,
    pub snapshot: SubscriptionSnapshot,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(crate) struct RemoteUnsubscribeReceipt {
    pub reference: SubscriptionReference,
    pub subscription_id: Uuid,
    pub local_stopped: bool,
    pub remote_confirmed: bool,
}

async fn settle_on_authentication_rejected<T>(
    db: &Database,
    reference: &SubscriptionReference,
    subscription_id: Uuid,
    response: Result<T, FederationClientError>,
) -> Result<T, FederationClientError> {
    if matches!(
        response,
        Err(FederationClientError::SubscriptionAuthenticationRejected)
    ) {
        db.settle_remote_subscription_revocation(reference, subscription_id)
            .await?;
    }
    response
}

/// Enroll at the peer, negotiating the event profile, and persist the negotiated profile.
async fn enroll_remote_subscription(
    db: &Database,
    resolved: &super::ResolvedPeer,
    caller: InstanceId,
    reference: &SubscriptionReference,
    subscription_id: Uuid,
) -> Result<SubscriptionSnapshot, FederationClientError> {
    // One enrollment at a time, so the bound profile read below cannot be rebound by a
    // concurrent enrollment of the same retry identity before this create crosses the network.
    static ENROLLMENT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _enrolling = ENROLLMENT.lock().await;
    let profile = db
        .remote_subscription_by_id(reference.instance_id, subscription_id)
        .await?
        .filter(|row| row.reference == *reference)
        .ok_or_else(|| {
            phoenix_db::DbError::Serialization("remote subscription unavailable".into())
        })?
        .event_profile;
    let request = SubscriptionV2Request {
        caller_instance_id: caller,
        reference: reference.clone(),
        subscription_id,
        operation: SubscriptionV2Operation::Create,
    };
    let (snapshot, profile) = settle_on_authentication_rejected(
        db,
        reference,
        subscription_id,
        negotiate_create(db, resolved, profile, &request).await,
    )
    .await?;
    db.mark_remote_subscription_enrolled(reference, subscription_id, profile)
        .await?;
    Ok(snapshot)
}

pub(crate) async fn create_saved_peer_subscription(
    db: &Database,
    resolved: &super::ResolvedPeer,
    product: ProductConversationId,
    requested_id: Option<Uuid>,
) -> Result<RemoteWatchReceipt, String> {
    let peer = resolved.connection();
    let reference = SubscriptionReference {
        instance_id: peer.peer_instance_id,
        product_conversation_id: product,
    };
    let existing = db
        .remote_subscription_for_management(&reference)
        .await
        .map_err(|error| error.to_string())?;
    if existing
        .as_ref()
        .is_some_and(|subscription| subscription.pending_unsubscribe)
    {
        return Err(
            "remote unsubscribe remains unconfirmed; retry it before enrolling again".into(),
        );
    }
    let id = existing.as_ref().map_or_else(
        || requested_id.unwrap_or_else(Uuid::new_v4),
        |row| row.subscription_id,
    );
    if requested_id.is_some_and(|requested| requested != id) {
        return Err("an active subscription already exists with a different ID".into());
    }
    // Persist the retry identity before crossing the network; a lost create response reuses it.
    db.save_remote_subscription(&reference, id)
        .await
        .map_err(|error| error.to_string())?;
    let caller = db.instance_id().await.map_err(|error| error.to_string())?;
    let snapshot = enroll_remote_subscription(db, resolved, caller, &reference, id)
        .await
        .map_err(|error| error.to_string())?;
    let subscription = db
        .remote_subscription_for_product(&reference)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "subscription ended during enrollment".to_string())?;
    Ok(RemoteWatchReceipt {
        subscription,
        snapshot,
    })
}

pub(crate) async fn unsubscribe_saved_peer(
    db: &Database,
    resolved: &super::ResolvedPeer,
    product: ProductConversationId,
) -> Result<RemoteUnsubscribeReceipt, String> {
    let peer = resolved.connection();
    let reference = SubscriptionReference {
        instance_id: peer.peer_instance_id,
        product_conversation_id: product,
    };
    let remote = db
        .remote_subscription_for_management(&reference)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "active or pending remote subscription not found".to_string())?;
    unsubscribe_remote(db, resolved, &remote).await
}

pub(crate) async fn unsubscribe_remote(
    db: &Database,
    peer: &super::ResolvedPeer,
    remote: &RemoteSubscription,
) -> Result<RemoteUnsubscribeReceipt, String> {
    db.begin_remote_unsubscribe(&remote.reference, remote.subscription_id)
        .await
        .map_err(|error| error.to_string())?;
    let response = request_peer(
        peer,
        &SubscriptionRequest {
            caller_instance_id: db.instance_id().await.map_err(|error| error.to_string())?,
            reference: remote.reference.clone(),
            subscription_id: remote.subscription_id,
            operation: SubscriptionOperation::Unsubscribe,
        },
    )
    .await;
    let remote_confirmed = match response {
        Ok(_) => {
            db.complete_remote_unsubscribe(&remote.reference, remote.subscription_id)
                .await
                .map_err(|error| error.to_string())?;
            true
        }
        Err(FederationClientError::SubscriptionAuthenticationRejected) => {
            db.complete_remote_unsubscribe(&remote.reference, remote.subscription_id)
                .await
                .map_err(|error| error.to_string())?;
            false
        }
        Err(error) => {
            tracing::debug!(%error, "remote unsubscribe unconfirmed; durable retry retained and local delivery stopped");
            false
        }
    };
    Ok(RemoteUnsubscribeReceipt {
        reference: remote.reference.clone(),
        subscription_id: remote.subscription_id,
        local_stopped: true,
        remote_confirmed,
    })
}

pub(crate) async fn sync_once(
    federation: Option<super::FederationEnabled>,
    db: &Database,
    runtime: &Arc<RuntimeManager>,
    remote: &RemoteSubscription,
) -> Result<(), String> {
    let federation = super::require_federation(federation).map_err(|error| error.to_string())?;
    db.touch_remote_subscription(remote)
        .await
        .map_err(|error| error.to_string())?;
    let peer = db
        .federation_peer_connection(remote.reference.instance_id)
        .await
        .map_err(|error| error.to_string())?
        .map(|connection| super::ResolvedPeer::new(connection, federation));
    let remote = db
        .remote_subscription_by_id(remote.reference.instance_id, remote.subscription_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "remote subscription unavailable".to_string())?;
    if remote.pending_unsubscribe {
        let peer = peer.ok_or_else(|| "saved peer unavailable; no local fallback".to_string())?;
        unsubscribe_remote(db, &peer, &remote).await?;
        return Ok(());
    }
    if remote.state == SubscriptionState::FailedGap {
        return drain_notifications(db, runtime, &remote, peer.as_ref()).await;
    }
    if remote.state != SubscriptionState::Active {
        return Ok(());
    }
    let peer = peer.ok_or_else(|| "saved peer unavailable; no local fallback".to_string())?;
    let caller = db.instance_id().await.map_err(|error| error.to_string())?;
    let remote = if remote.enrolled {
        remote
    } else {
        enroll_remote_subscription(db, &peer, caller, &remote.reference, remote.subscription_id)
            .await
            .map_err(|error| error.to_string())?;
        db.remote_subscription_by_id(remote.reference.instance_id, remote.subscription_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "remote subscription unavailable".to_string())?
    };
    let response = request_peer_profile(
        &peer,
        remote.event_profile,
        &SubscriptionV2Request {
            caller_instance_id: caller,
            reference: remote.reference.clone(),
            subscription_id: remote.subscription_id,
            operation: SubscriptionV2Operation::Replay {
                after: remote.admitted_cursor,
            },
        },
    )
    .await;
    let response = match settle_on_authentication_rejected(
        db,
        &remote.reference,
        remote.subscription_id,
        response,
    )
    .await
    {
        Ok(response) => response,
        Err(FederationClientError::SubscriptionAuthenticationRejected) => {
            db.settle_remote_subscription_revocation(&remote.reference, remote.subscription_id)
                .await
                .map_err(|error| error.to_string())?;
            return Ok(());
        }
        Err(error) => return Err(error.to_string()),
    };
    let SubscriptionV2Result::Replay { replay } = response else {
        return Err("replay response required".into());
    };
    db.stage_remote_replay(&remote, &replay)
        .await
        .map_err(|error| error.to_string())?;
    let remote = db
        .remote_subscription_by_id(remote.reference.instance_id, remote.subscription_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "remote subscription unavailable".to_string())?;
    if remote.pending_unsubscribe {
        return Ok(());
    }
    if remote.state == SubscriptionState::FailedGap {
        return drain_notifications(db, runtime, &remote, Some(&peer)).await;
    }
    if remote.state != SubscriptionState::Active {
        return Ok(());
    }
    drain_notifications(db, runtime, &remote, Some(&peer)).await
}

fn next_pending_notification(notifications: Vec<RemoteNotification>) -> Option<RemoteNotification> {
    let mut gap = None;
    for notification in notifications {
        if matches!(
            notification.disposition,
            RemoteNotificationDisposition::Accepted { .. }
                | RemoteNotificationDisposition::Suppressed { .. }
        ) {
            continue;
        }
        match &notification.content {
            SubscriptionEventDelivery::Fact { .. } => return Some(notification),
            SubscriptionEventDelivery::Gap { .. } => gap = Some(notification),
        }
    }
    gap
}

#[allow(clippy::too_many_lines)]
async fn drain_notifications(
    db: &Database,
    runtime: &Arc<RuntimeManager>,
    remote: &RemoteSubscription,
    peer: Option<&super::ResolvedPeer>,
) -> Result<(), String> {
    let Some(target) = db
        .coordinator_watch_target()
        .await
        .map_err(|error| error.to_string())?
    else {
        return Ok(());
    };
    let service =
        crate::send_chat_service::SendChatApplicationService::new(db.clone(), runtime.clone());
    let Some(notification) = next_pending_notification(
        db.pending_remote_notifications(remote)
            .await
            .map_err(|error| error.to_string())?,
    ) else {
        return Ok(());
    };
    if matches!(notification.content, SubscriptionEventDelivery::Fact { .. })
        && !matches!(
            notification.disposition,
            RemoteNotificationDisposition::Authorized { .. }
        )
    {
        match db
            .request_remote_notification_authorization(remote, &notification.admission_id)
            .await
            .map_err(|error| error.to_string())?
        {
            RemoteAuthorizationRequest::Active
            | RemoteAuthorizationRequest::TerminalAttempt { .. } => {}
            RemoteAuthorizationRequest::TerminalExhausted => return Ok(()),
        }
        let peer =
            peer.ok_or_else(|| "saved peer unavailable for delivery authorization".to_string())?;
        let response = request_peer_profile(
            peer,
            remote.event_profile,
            &SubscriptionV2Request {
                caller_instance_id: db.instance_id().await.map_err(|error| error.to_string())?,
                reference: remote.reference.clone(),
                subscription_id: remote.subscription_id,
                operation: SubscriptionV2Operation::Authorize {
                    delivery: notification.content.clone(),
                },
            },
        )
        .await;
        let (authorization, navigation) = match response {
            Ok(SubscriptionV2Result::Authorization {
                authorization,
                navigation,
            }) => (authorization, navigation),
            Err(FederationClientError::SubscriptionAuthenticationRejected) => {
                db.settle_remote_subscription_revocation(&remote.reference, remote.subscription_id)
                    .await
                    .map_err(|error| error.to_string())?;
                return Ok(());
            }
            Err(error) => return Err(error.to_string()),
            _ => return Err("authorization receipt required".into()),
        };
        match authorization {
            SubscriptionAuthorization::Authorized { authorization_id } => {
                let navigation = navigation
                    .ok_or_else(|| "authorized source navigation required".to_string())?;
                db.confirm_remote_authorization(
                    remote,
                    &notification.admission_id,
                    authorization_id,
                    &navigation.stable_path,
                    &navigation.source_path,
                )
                .await
                .map_err(|error| error.to_string())?;
            }
            SubscriptionAuthorization::EvidenceExpired => {
                db.suppress_remote_notification(
                    remote,
                    &notification.admission_id,
                    RemoteSuppressionReason::EvidenceExpired,
                )
                .await
                .map_err(|error| error.to_string())?;
                return Ok(());
            }
            SubscriptionAuthorization::Refresh => return Ok(()),
            SubscriptionAuthorization::Rejected { reason } => {
                let suppression_reason = match reason {
                    SubscriptionEnd::Revoked => RemoteSuppressionReason::TrustRevoked,
                    SubscriptionEnd::Unsubscribed | SubscriptionEnd::SourceClosed => {
                        RemoteSuppressionReason::SubscriptionEnded
                    }
                };
                db.suppress_remote_notification(
                    remote,
                    &notification.admission_id,
                    suppression_reason,
                )
                .await
                .map_err(|error| error.to_string())?;
                db.end_remote_subscription(&remote.reference, remote.subscription_id, reason)
                    .await
                    .map_err(|error| error.to_string())?;
                return Ok(());
            }
        }
    }
    let text = notification_text(&notification)?;
    let outcome = service
        .send(crate::send_chat_service::SendChatRequest {
            conversation_id: target.clone(),
            origin: phoenix_core::domain::db_schema::InputOrigin::SubscriptionEvent {
                event_id: notification.admission_id.clone(),
            },
            text,
            message_id: notification.admission_id,
            images: vec![],
            files: vec![],
            user_agent: None,
            expansion_policy: crate::send_chat_service::MessageExpansionPolicy::LiteralText,
        })
        .await
        .map_err(|error| error.to_string())?;
    match outcome {
        crate::send_chat_service::SendChatOutcome::Delivered
        | crate::send_chat_service::SendChatOutcome::AlreadyPersisted
        | crate::send_chat_service::SendChatOutcome::QueuedAsSteering => {}
        crate::send_chat_service::SendChatOutcome::Rejected { message, .. } => return Err(message),
    }
    Ok(())
}

const TERMINAL_OR_GAP_FRAMING: &str = "Federated conversation subscription notification (terminal execution facts or an explicit retention gap; not task completion).";
const WAIT_FRAMING: &str = "Federated conversation subscription notification: the watched remote conversation entered a wait ({wait}). This is a wait, not execution completion and not task completion. The wait may already be resolved; check the current state with read_conversation using the instance from this notification. For a task approval, read the plan with inspect_task_proposal and decide it with decide_task_proposal, passing the same instance; if that peer reports it lacks the capability, only its user can decide. The conversation and transcript identifiers below are asserted by the authenticated peer.";

/// Coordinator text for one staged delivery. Carries only structured identifiers; never peer text.
fn notification_text(notification: &RemoteNotification) -> Result<String, String> {
    let wait = match &notification.content {
        SubscriptionEventDelivery::Fact { fact } => match fact.body {
            SubscriptionEventBody::TaskApprovalWait { .. } => Some("task approval"),
            SubscriptionEventBody::QuestionWait { .. } => Some("question awaiting a response"),
            SubscriptionEventBody::Terminal { .. } => None,
        },
        SubscriptionEventDelivery::Gap { .. } => None,
    };
    let Some(wait) = wait else {
        // Terminal and gap deliveries keep their terminal-fact v1 literal.
        let delivery =
            SubscriptionDelivery::try_from(notification.content.clone()).map_err(str::to_owned)?;
        let literal = serde_json::to_string(&SubscriptionNotificationLiteral {
            reference: &notification.reference,
            subscription_id: notification.subscription_id,
            delivery: &delivery,
        })
        .map_err(|error| error.to_string())?;
        return Ok(format!("{TERMINAL_OR_GAP_FRAMING} {literal}"));
    };
    let literal = serde_json::to_string(&SubscriptionNotificationLiteral {
        reference: &notification.reference,
        subscription_id: notification.subscription_id,
        delivery: &notification.content,
    })
    .map_err(|error| error.to_string())?;
    Ok(format!(
        "{} {literal}",
        WAIT_FRAMING.replace("{wait}", wait)
    ))
}

pub(crate) const SYNC_PASS_BUDGET: std::time::Duration = std::time::Duration::from_millis(250);

#[derive(Default)]
pub(crate) struct SubscriptionSync {
    pending: Option<tokio::task::JoinHandle<()>>,
}

impl SubscriptionSync {
    pub(crate) async fn sync_pass(&mut self, runtime: &Arc<RuntimeManager>) {
        let Ok(owner) = runtime.acquire_local_authority_pass() else {
            if let Some(pending) = self.pending.take() {
                pending.abort();
            }
            return;
        };
        let pending = self.pending.get_or_insert_with(|| {
            let runtime = runtime.clone();
            tokio::spawn(async move {
                let _owner = owner;
                sync_pass_inner(&runtime).await;
            })
        });
        match phoenix_time::timer::timeout(SYNC_PASS_BUDGET, pending).await {
            Ok(result) => {
                self.pending = None;
                if let Err(error) = result {
                    tracing::warn!(%error, "federated subscription sync task failed");
                }
            }
            Err(_) => {
                tracing::debug!(
                    "federated subscription sync budget exhausted; in-flight work retained"
                );
            }
        }
    }
}

impl Drop for SubscriptionSync {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.abort();
        }
    }
}

pub(crate) async fn sync_pass_inner(runtime: &Arc<RuntimeManager>) {
    if runtime.federation().is_none() {
        return;
    }
    let db = runtime.db();
    match db.next_remote_subscription_sync_batch(4).await {
        Ok(rows) => {
            for remote in rows {
                if let Err(error) = sync_once(runtime.federation(), db, runtime, &remote).await {
                    tracing::debug!(%error, "bounded federated subscription sync deferred");
                }
            }
        }
        Err(error) => tracing::warn!(%error, "remote subscription discovery failed"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct OwnerSubscriptionRequest {
    pub instance: String,
    pub product_conversation_id: ProductConversationId,
    pub subscription_id: Uuid,
}
pub async fn owner_create(
    owner: FederationOwnerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<OwnerSubscriptionRequest>,
) -> Response {
    let selector = match InstanceSelector::parse(&request.instance) {
        Ok(selector) => selector,
        Err(error) => {
            tracing::debug!(%error, "owner subscription peer resolution failed");
            return rejected(StatusCode::CONFLICT);
        }
    };
    let peer = match state.db.resolve_federation_peer(&selector).await {
        Ok(connection) => super::ResolvedPeer::new(connection, owner.federation),
        Err(error) => {
            tracing::debug!(%error, "owner subscription peer resolution failed");
            return rejected(StatusCode::CONFLICT);
        }
    };
    match create_saved_peer_subscription(
        &state.db,
        &peer,
        request.product_conversation_id,
        Some(request.subscription_id),
    )
    .await
    {
        Ok(remote) => Json(remote).into_response(),
        Err(error) => {
            tracing::debug!(%error, "owner subscription create failed");
            rejected(StatusCode::CONFLICT)
        }
    }
}
pub async fn owner_list(
    _: FederationOwnerAuthenticated,
    State(state): State<AppState>,
) -> Response {
    match state.db.remote_subscriptions(None, 1024).await {
        Ok(rows) => Json(rows).into_response(),
        Err(_) => rejected(StatusCode::INTERNAL_SERVER_ERROR),
    }
}
#[derive(Serialize)]
struct OwnerSubscriptionSyncReceipt {
    synced_once: bool,
}

pub async fn owner_sync(
    owner: FederationOwnerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<OwnerSubscriptionRequest>,
) -> Response {
    let peer = match InstanceSelector::parse(request.instance) {
        Ok(selector) => match state.db.resolve_federation_peer(&selector).await {
            Ok(peer) => super::ResolvedPeer::new(peer, owner.federation),
            Err(error) => return rejected(peer_lookup_failure(&error)),
        },
        Err(_) => return rejected(StatusCode::UNPROCESSABLE_ENTITY),
    };
    let reference = SubscriptionReference {
        instance_id: peer.instance_id(),
        product_conversation_id: request.product_conversation_id,
    };
    match state
        .db
        .remote_subscription_by_id(peer.instance_id(), request.subscription_id)
        .await
    {
        Ok(Some(remote)) if remote.reference == reference => {
            match sync_once(Some(owner.federation), &state.db, &state.runtime, &remote).await {
                Ok(()) => Json(OwnerSubscriptionSyncReceipt { synced_once: true }).into_response(),
                Err(error) => {
                    tracing::debug!(%error, "owner subscription sync failed");
                    rejected(StatusCode::BAD_GATEWAY)
                }
            }
        }
        Ok(_) => rejected(StatusCode::NOT_FOUND),
        Err(_) => rejected(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn peer_lookup_failure(error: &phoenix_db::DbError) -> StatusCode {
    if matches!(
        error,
        phoenix_db::DbError::FederationPeerNotFound | phoenix_db::DbError::FederationPeerAmbiguous
    ) {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

pub async fn owner_unsubscribe(
    owner: FederationOwnerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<OwnerSubscriptionRequest>,
) -> Response {
    let Ok(selector) = InstanceSelector::parse(request.instance.clone()) else {
        return rejected(StatusCode::UNPROCESSABLE_ENTITY);
    };
    let peer = match state.db.resolve_federation_peer(&selector).await {
        Ok(peer) => super::ResolvedPeer::new(peer, owner.federation),
        Err(error) => return rejected(peer_lookup_failure(&error)),
    };
    let reference = SubscriptionReference {
        instance_id: peer.instance_id(),
        product_conversation_id: request.product_conversation_id.clone(),
    };
    let remote = match state
        .db
        .remote_subscription_by_id(peer.instance_id(), request.subscription_id)
        .await
    {
        Ok(Some(remote)) => remote,
        Ok(None) => return rejected(StatusCode::NOT_FOUND),
        Err(_) => return rejected(StatusCode::INTERNAL_SERVER_ERROR),
    };
    if remote.reference != reference {
        return rejected(StatusCode::NOT_FOUND);
    }
    match unsubscribe_remote(&state.db, &peer, &remote).await {
        Ok(receipt) => Json(receipt).into_response(),
        Err(error) => {
            tracing::debug!(%error, "owner unsubscribe failed before receipt");
            rejected(StatusCode::BAD_GATEWAY)
        }
    }
}

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct NotificationQuery {
    pub destination_instance_id: InstanceId,
    pub subscription_id: Uuid,
    pub after: Option<SubscriptionCursor>,
}
pub async fn owner_notifications(
    _: FederationOwnerAuthenticated,
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<NotificationQuery>,
) -> Response {
    let remote = match state
        .db
        .remote_subscription_by_id(query.destination_instance_id, query.subscription_id)
        .await
    {
        Ok(Some(remote)) => remote,
        Ok(None) => return rejected(StatusCode::NOT_FOUND),
        Err(_) => return rejected(StatusCode::INTERNAL_SERVER_ERROR),
    };
    match state
        .db
        .remote_notification_history(&remote, query.after.unwrap_or(SubscriptionCursor::START))
        .await
    {
        Ok(records) => Json(records).into_response(),
        Err(_) => rejected(StatusCode::INTERNAL_SERVER_ERROR),
    }
}
