//! Peer route for a remote Coordinator to answer a question a watched
//! conversation is waiting on. The destination applies the same gates as the
//! local `answer_conversation_question`: the question must be the current
//! request, and it must have been reported to this caller's wait-profile
//! subscription.

use std::collections::{BTreeMap, HashMap};

use super::*;
use crate::coordinator_tools::answer_question::{check_answer, Refusal};
use crate::state_machine::state::QuestionAnnotation;
use phoenix_core::domain::db_schema::{InputOrigin, SourceToolCall};
use phoenix_core::domain::sm_event::QuestionAnswerSource;
use sha2::Digest as _;

pub(crate) const ANSWER_ROUTE: &str = "/api/federation/peer/question-answer";
pub(crate) const ANSWER_REQUEST_BYTES: usize = 64 * 1024;
pub(crate) const ANSWER_RESPONSE_BYTES: usize = 16 * 1024;
const MAX_ANSWER_ENTRIES: usize = 64;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuestionAnswerRequest {
    pub destination_instance_id: InstanceId,
    pub caller_instance_id: InstanceId,
    /// The transcript the question wait event named.
    pub transcript_id: String,
    pub request_id: String,
    pub answers: BTreeMap<String, String>,
    pub notes: BTreeMap<String, String>,
    source: RemoteCoordinatorAttestation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum AnswerOutcome {
    Answered,
    /// The same call already answered this request; nothing was redone.
    Replayed,
    /// The question was never reported to this caller's subscription.
    NotHandedOver,
    NotWaiting {
        conversation_state: String,
    },
    StaleRequest {
        current_request_id: String,
    },
    AnswersMismatch,
    StaleTranscript {
        current_transcript_id: String,
    },
    Refused {
        reason: String,
    },
}

impl AnswerOutcome {
    /// A destination's free text, bounded and marked as the peer's.
    pub(crate) fn mark_peer_text(self) -> Self {
        use super::peer_text::PeerSuppliedText;
        match self {
            Self::Refused { reason } => Self::Refused {
                reason: PeerSuppliedText::from_peer(&reason).to_string(),
            },
            Self::NotWaiting { conversation_state } => Self::NotWaiting {
                conversation_state: PeerSuppliedText::from_peer(&conversation_state).to_string(),
            },
            other @ (Self::Answered
            | Self::Replayed
            | Self::NotHandedOver
            | Self::StaleRequest { .. }
            | Self::AnswersMismatch
            | Self::StaleTranscript { .. }) => other,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuestionAnswerResponse {
    pub destination_instance_id: InstanceId,
    pub caller_instance_id: InstanceId,
    pub transcript_id: String,
    pub request_id: String,
    pub outcome: AnswerOutcome,
}

fn request_valid(request: &QuestionAnswerRequest) -> bool {
    native_domain_identity_valid(&request.transcript_id)
        && native_domain_identity_valid(&request.request_id)
        && !request.answers.is_empty()
        && request.answers.len() <= MAX_ANSWER_ENTRIES
        && request.notes.len() <= MAX_ANSWER_ENTRIES
}

/// The message that records this answer, derived from the source call so an
/// exact retry names the same message.
fn answer_message_id(caller: InstanceId, source_call: &RemoteSourceToolCall) -> String {
    let mut digest = sha2::Sha256::new();
    digest.update(b"phoenix-remote-question-answer-v1");
    digest.update(caller.to_string().as_bytes());
    for locator in [&source_call.message_id.0, &source_call.tool_use_id.0] {
        digest.update((locator.len() as u64).to_be_bytes());
        digest.update(locator.as_bytes());
    }
    let hex = digest
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            use std::fmt::Write as _;
            write!(text, "{byte:02x}").expect("writing to String cannot fail");
            text
        });
    format!("question-answer:{hex}")
}

pub(crate) async fn answer(
    State(state): State<AppState>,
    peer: PeerAuthenticated,
    request: Result<Json<QuestionAnswerRequest>, axum::extract::rejection::JsonRejection>,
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
        answer_result(&state, peer, request).await.into_response()
    };
    peer_write_join_response(&runtime, tokio::spawn(operation).await).await
}

async fn answer_result(
    state: &AppState,
    peer: PeerAuthenticated,
    request: Result<Json<QuestionAnswerRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, NativeActionFailure> {
    let Json(request) = request.map_err(|error| native_json_rejection(&error))?;
    if !request_valid(&request) {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    let local = state.db.instance_id().await.map_err(native_error)?;
    native_peer_authority(
        peer.clone(),
        request.caller_instance_id,
        request.destination_instance_id,
        local,
    )?;
    let outcome = answer_outcome(state, &peer, &request).await?;
    native_json(
        &QuestionAnswerResponse {
            destination_instance_id: local,
            caller_instance_id: request.caller_instance_id,
            transcript_id: request.transcript_id,
            request_id: request.request_id,
            outcome,
        },
        ANSWER_RESPONSE_BYTES,
    )
}

#[allow(clippy::too_many_lines)]
async fn answer_outcome(
    state: &AppState,
    peer: &PeerAuthenticated,
    request: &QuestionAnswerRequest,
) -> Result<AnswerOutcome, NativeActionFailure> {
    let conversation = state
        .db
        .get_conversation(&request.transcript_id)
        .await
        .map_err(native_db_error)?;
    if conversation.runtime_role != crate::work_scope::RuntimeRole::User {
        return Err(StatusCode::CONFLICT.into());
    }
    let handed = state
        .db
        .caller_was_handed_question(
            &peer.send_authority,
            conversation.product_conversation_id.as_str(),
            &request.request_id,
        )
        .await
        .map_err(|error| {
            if matches!(error, phoenix_db::DbError::FederationSendAuthorityInactive) {
                NativeActionFailure::from(StatusCode::FORBIDDEN)
            } else {
                native_db_error(error)
            }
        })?;
    if !handed {
        return Ok(AnswerOutcome::NotHandedOver);
    }
    let aggregate = state
        .db
        .get_ordinary_product_conversation(&conversation.product_conversation_id)
        .await
        .map_err(native_db_error)?;
    if aggregate.latest_transcript_row_id != conversation.id {
        return Ok(AnswerOutcome::StaleTranscript {
            current_transcript_id: aggregate.latest_transcript_row_id,
        });
    }
    let source_call = &request.source.source_call;
    let message_id = answer_message_id(request.caller_instance_id, source_call);
    let message_id_for_replay = message_id.clone();
    if state
        .db
        .transcript_has_message(&conversation.id, &message_id)
        .await
        .map_err(native_db_error)?
    {
        return Ok(AnswerOutcome::Replayed);
    }
    let answers: HashMap<String, String> = request.answers.clone().into_iter().collect();
    let notes: HashMap<String, String> = request.notes.clone().into_iter().collect();
    let request_id = match check_answer(&conversation.state, &request.request_id, &answers, &notes)
    {
        Ok(request_id) => request_id,
        Err(Refusal::StaleRequest { current, .. }) => {
            return Ok(AnswerOutcome::StaleRequest {
                current_request_id: current,
            });
        }
        Err(Refusal::AnswersMismatch { .. }) => return Ok(AnswerOutcome::AnswersMismatch),
        Err(
            Refusal::NotWaiting
            | Refusal::SelfTarget
            | Refusal::NotMonitored
            | Refusal::NotHandedOver,
        ) => {
            return Ok(AnswerOutcome::NotWaiting {
                conversation_state: conversation.state.variant_name().to_owned(),
            });
        }
    };
    let annotations = (!notes.is_empty()).then(|| {
        notes
            .into_iter()
            .map(|(question, notes)| {
                (
                    question,
                    QuestionAnnotation {
                        preview: None,
                        notes: Some(notes),
                    },
                )
            })
            .collect()
    });
    let origin = InputOrigin::RemoteCoordinator {
        instance_id: request.caller_instance_id,
        product_conversation_id: request.source.product_conversation_id.clone(),
        transcript_id: request.source.transcript_id.to_string(),
        source_call: Some(Box::new(SourceToolCall {
            message_id: source_call.message_id.0.clone(),
            tool_use_id: source_call.tool_use_id.0.clone(),
        })),
    };
    let service = crate::send_chat_service::SendChatApplicationService::new(
        state.db.clone(),
        state.runtime.clone(),
    );
    Ok(
        match service
            .respond_to_question(
                &conversation.id,
                Some(request_id),
                answers,
                annotations,
                Some(QuestionAnswerSource { message_id, origin }),
            )
            .await
        {
            Ok(()) => AnswerOutcome::Answered,
            Err(error) => {
                // A concurrent retry of the same call can lose the race for the
                // conversation lock after the first call already answered.
                if state
                    .db
                    .transcript_has_message(&conversation.id, &message_id_for_replay)
                    .await
                    .map_err(native_db_error)?
                {
                    AnswerOutcome::Replayed
                } else {
                    AnswerOutcome::Refused {
                        reason: crate::task_proposal_actions::app_error_text(error),
                    }
                }
            }
        },
    )
}

pub(crate) struct RemoteAnswer {
    pub transcript_id: String,
    pub request_id: String,
    pub answers: BTreeMap<String, String>,
    pub notes: BTreeMap<String, String>,
}

pub(crate) async fn remote_answer(
    db: &Database,
    peer: &ResolvedPeer,
    answer: RemoteAnswer,
    ctx: &phoenix_tools::ToolContext,
) -> Result<AnswerOutcome, FederationClientError> {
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
    let request = QuestionAnswerRequest {
        destination_instance_id,
        caller_instance_id,
        transcript_id: answer.transcript_id,
        request_id: answer.request_id,
        answers: answer.answers,
        notes: answer.notes,
        source: RemoteCoordinatorAttestation {
            product_conversation_id: source_product,
            transcript_id,
            source_call,
        },
    };
    if !request_valid(&request) {
        return Err(native_protocol("invalid question answer"));
    }
    let response: QuestionAnswerResponse = native_post(
        peer,
        ANSWER_ROUTE,
        &request,
        ANSWER_REQUEST_BYTES,
        ANSWER_RESPONSE_BYTES,
    )
    .await?;
    if response.destination_instance_id != destination_instance_id
        || response.caller_instance_id != caller_instance_id
        || response.transcript_id != request.transcript_id
        || response.request_id != request.request_id
    {
        return Err(native_protocol(
            "response identities do not match the answer request",
        ));
    }
    Ok(response.outcome.mark_peer_text())
}
