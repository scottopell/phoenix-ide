//! Peer routes for a remote Coordinator's review of a pending task proposal.
//! The destination applies the same [`TaskProposalService`] a local Coordinator
//! uses; these routes add only identity checks and the wire shape.

use super::*;
use crate::task_proposal_actions::{
    DecisionOutcome, DecisionRequest, Inspection, ProposalError, TaskProposalService,
};
use phoenix_core::domain::db_schema::{InputOrigin, SourceToolCall};
use phoenix_core::domain::task_approval::{DelegatedChoice, ProposalGuard};
use phoenix_db::TaskDecisionSourceKey;

pub(crate) const INSPECT_ROUTE: &str = "/api/federation/peer/task-proposal-inspect";
pub(crate) const DECIDE_ROUTE: &str = "/api/federation/peer/task-proposal-decide";
pub(crate) const INSPECT_REQUEST_BYTES: usize = 4096;
pub(crate) const DECIDE_REQUEST_BYTES: usize = 64 * 1024;
pub(crate) const INSPECT_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const DECIDE_RESPONSE_BYTES: usize = 16 * 1024;
/// Bound on requested-changes text, enforced on the wire and in the tool.
pub(crate) const MAX_FEEDBACK_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_field_names)]
pub(crate) struct TaskProposalInspectRequest {
    pub destination_instance_id: InstanceId,
    pub caller_instance_id: InstanceId,
    pub product_conversation_id: ProductConversationId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskProposalInspectResponse {
    pub destination_instance_id: InstanceId,
    pub caller_instance_id: InstanceId,
    pub product_conversation_id: ProductConversationId,
    pub inspection: Inspection,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskProposalDecideRequest {
    pub destination_instance_id: InstanceId,
    pub caller_instance_id: InstanceId,
    pub product_conversation_id: ProductConversationId,
    pub transcript_id: String,
    pub guard: ProposalGuard,
    pub choice: DelegatedChoice,
    source: RemoteCoordinatorAttestation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskProposalDecideResponse {
    pub destination_instance_id: InstanceId,
    pub caller_instance_id: InstanceId,
    pub product_conversation_id: ProductConversationId,
    pub transcript_id: String,
    pub outcome: DecisionOutcome,
}

pub(crate) fn feedback_is_valid(choice: &DelegatedChoice) -> bool {
    match choice {
        DelegatedChoice::RequestChanges { feedback } => {
            !feedback.trim().is_empty() && feedback.len() <= MAX_FEEDBACK_BYTES
        }
        DelegatedChoice::Approve | DelegatedChoice::Reject => true,
    }
}

fn decide_request_valid(request: &TaskProposalDecideRequest) -> bool {
    native_domain_identity_valid(request.product_conversation_id.as_str())
        && native_domain_identity_valid(&request.transcript_id)
        && native_domain_identity_valid(&request.guard.occurrence.assistant_message_id)
        && native_domain_identity_valid(&request.guard.occurrence.tool_use_id)
        && request.guard.body_sha256.len() == 64
        && feedback_is_valid(&request.choice)
}

// ---- destination (server) side -------------------------------------------

pub(crate) async fn inspect(
    State(state): State<AppState>,
    peer: PeerAuthenticated,
    request: Result<Json<TaskProposalInspectRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if state.runtime.local_authority_is_closed() {
        return std::future::pending().await;
    }
    let response = inspect_result(&state, peer, request).await;
    peer_authority_response(&state.runtime, response.into_response()).await
}

async fn inspect_result(
    state: &AppState,
    peer: PeerAuthenticated,
    request: Result<Json<TaskProposalInspectRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, NativeActionFailure> {
    let Json(request) = request.map_err(|error| native_json_rejection(&error))?;
    if !native_domain_identity_valid(request.product_conversation_id.as_str()) {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    let local = state.db.instance_id().await.map_err(native_error)?;
    native_peer_authority(
        peer.clone(),
        request.caller_instance_id,
        request.destination_instance_id,
        local,
    )?;
    state
        .db
        .require_active_federation_send_authority(&peer.send_authority)
        .await
        .map_err(|_| NativeActionFailure::from(StatusCode::FORBIDDEN))?;
    let inspection = TaskProposalService::new(state.runtime.clone())
        .inspect(&request.product_conversation_id)
        .await
        .map_err(proposal_failure)?;
    native_json(
        &TaskProposalInspectResponse {
            destination_instance_id: local,
            caller_instance_id: request.caller_instance_id,
            product_conversation_id: request.product_conversation_id,
            inspection,
        },
        INSPECT_RESPONSE_BYTES,
    )
}

pub(crate) async fn decide(
    State(state): State<AppState>,
    peer: PeerAuthenticated,
    request: Result<Json<TaskProposalDecideRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if state.runtime.local_authority_is_closed() {
        return std::future::pending().await;
    }
    let Ok(authority_pass) = state.runtime.acquire_local_authority_pass() else {
        return std::future::pending().await;
    };
    let runtime = state.runtime.clone();
    let operation = async move {
        let _authority_pass = authority_pass;
        decide_result(&state, peer, request).await.into_response()
    };
    peer_write_join_response(&runtime, tokio::spawn(operation).await).await
}

async fn decide_result(
    state: &AppState,
    peer: PeerAuthenticated,
    request: Result<Json<TaskProposalDecideRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, NativeActionFailure> {
    let Json(request) = request.map_err(|error| native_json_rejection(&error))?;
    if !decide_request_valid(&request) {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    let local = state.db.instance_id().await.map_err(native_error)?;
    native_peer_authority(
        peer.clone(),
        request.caller_instance_id,
        request.destination_instance_id,
        local,
    )?;
    let source_call = &request.source.source_call;
    let origin = InputOrigin::RemoteCoordinator {
        instance_id: request.caller_instance_id,
        product_conversation_id: request.source.product_conversation_id.clone(),
        transcript_id: request.source.transcript_id.to_string(),
        source_call: Some(Box::new(SourceToolCall {
            message_id: source_call.message_id.0.clone(),
            tool_use_id: source_call.tool_use_id.0.clone(),
        })),
    };
    let source = TaskDecisionSourceKey {
        instance_id: request.caller_instance_id.to_string(),
        transcript_id: request.source.transcript_id.to_string(),
        message_id: source_call.message_id.0.clone(),
        tool_use_id: source_call.tool_use_id.0.clone(),
    };
    let outcome = TaskProposalService::new(state.runtime.clone())
        .decide(
            DecisionRequest {
                product_conversation_id: request.product_conversation_id.clone(),
                transcript_id: request.transcript_id.clone(),
                guard: request.guard,
                choice: request.choice,
                source,
                origin,
            },
            Some(&peer.send_authority),
        )
        .await
        .map_err(proposal_failure)?;
    native_json(
        &TaskProposalDecideResponse {
            destination_instance_id: local,
            caller_instance_id: request.caller_instance_id,
            product_conversation_id: request.product_conversation_id,
            transcript_id: request.transcript_id,
            outcome,
        },
        DECIDE_RESPONSE_BYTES,
    )
}

fn proposal_failure(error: ProposalError) -> NativeActionFailure {
    match error {
        ProposalError::NotFound => StatusCode::NOT_FOUND.into(),
        ProposalError::NotEligibleTarget | ProposalError::BodyTooLarge => {
            StatusCode::CONFLICT.into()
        }
        ProposalError::AuthorityInactive => StatusCode::FORBIDDEN.into(),
        ProposalError::Internal(message) => native_error(message),
    }
}

// ---- caller (client) side ------------------------------------------------

pub(crate) async fn remote_inspect(
    db: &Database,
    peer: &ResolvedPeer,
    product_conversation_id: ProductConversationId,
) -> Result<Inspection, FederationClientError> {
    let caller_instance_id = db.instance_id().await?;
    let destination_instance_id = peer.instance_id();
    native_client_identity(db, peer, caller_instance_id, destination_instance_id).await?;
    let request = TaskProposalInspectRequest {
        destination_instance_id,
        caller_instance_id,
        product_conversation_id,
    };
    let response: TaskProposalInspectResponse = native_post(
        peer,
        INSPECT_ROUTE,
        &request,
        INSPECT_REQUEST_BYTES,
        INSPECT_RESPONSE_BYTES,
    )
    .await?;
    if response.destination_instance_id != destination_instance_id
        || response.caller_instance_id != caller_instance_id
        || response.product_conversation_id != request.product_conversation_id
    {
        return Err(native_protocol(
            "response identities do not match the inspection request",
        ));
    }
    match &response.inspection {
        Inspection::Pending(pending)
            if pending.product_conversation_id != request.product_conversation_id =>
        {
            Err(native_protocol("inspection names a different conversation"))
        }
        Inspection::NotPending {
            product_conversation_id,
            ..
        } if *product_conversation_id != request.product_conversation_id => {
            Err(native_protocol("inspection names a different conversation"))
        }
        Inspection::Pending(_) | Inspection::NotPending { .. } => {
            Ok(response.inspection.mark_peer_text())
        }
    }
}

pub(crate) struct RemoteDecision {
    pub product_conversation_id: ProductConversationId,
    pub transcript_id: String,
    pub guard: ProposalGuard,
    pub choice: DelegatedChoice,
}

pub(crate) async fn remote_decide(
    db: &Database,
    peer: &ResolvedPeer,
    decision: RemoteDecision,
    ctx: &phoenix_tools::ToolContext,
) -> Result<DecisionOutcome, FederationClientError> {
    let caller_instance_id = db.instance_id().await?;
    let destination_instance_id = peer.instance_id();
    native_client_identity(db, peer, caller_instance_id, destination_instance_id).await?;
    let source_call = ctx.source_tool_call().ok_or_else(|| {
        FederationClientError::ProvenanceMismatch("trusted source tool call unavailable".into())
    })?;
    db.require_current_coordinator_transcript(&ctx.conversation_id)
        .await?;
    let source = db.get_conversation(&ctx.conversation_id).await?;
    let RemoteSenderAttestation::Coordinator {
        product_conversation_id: source_product,
        transcript_id,
        source_call: Some(source_call),
    } = RemoteSenderAttestation::from_conversation(source, source_call)
        .map_err(FederationClientError::ProvenanceMismatch)?
    else {
        return Err(FederationClientError::ProvenanceMismatch(
            "source is not a Coordinator tool call".into(),
        ));
    };
    let RemoteDecision {
        product_conversation_id,
        transcript_id: target_transcript_id,
        guard,
        choice,
    } = decision;
    let request = TaskProposalDecideRequest {
        destination_instance_id,
        caller_instance_id,
        product_conversation_id,
        transcript_id: target_transcript_id,
        guard,
        choice,
        source: RemoteCoordinatorAttestation {
            product_conversation_id: source_product,
            transcript_id,
            source_call,
        },
    };
    if !decide_request_valid(&request) {
        return Err(native_protocol("invalid task proposal decision"));
    }
    let response: TaskProposalDecideResponse = native_post(
        peer,
        DECIDE_ROUTE,
        &request,
        DECIDE_REQUEST_BYTES,
        DECIDE_RESPONSE_BYTES,
    )
    .await?;
    if response.destination_instance_id != destination_instance_id
        || response.caller_instance_id != caller_instance_id
        || response.product_conversation_id != request.product_conversation_id
        || response.transcript_id != request.transcript_id
    {
        return Err(native_protocol(
            "response identities do not match the decision request",
        ));
    }
    match &response.outcome {
        DecisionOutcome::Applied { occurrence, .. }
        | DecisionOutcome::Replayed { occurrence, .. }
            if *occurrence != request.guard.occurrence =>
        {
            Err(native_protocol(
                "response names a different proposal occurrence than the request",
            ))
        }
        DecisionOutcome::Applied { .. }
        | DecisionOutcome::Replayed { .. }
        | DecisionOutcome::Stale(_)
        | DecisionOutcome::NotPending { .. }
        | DecisionOutcome::Conflict(_)
        | DecisionOutcome::Refused { .. } => Ok(response.outcome.mark_peer_text()),
    }
}
