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
    /// The same call earlier carried a different request; nothing was done.
    SourceCallReused,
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
            | Self::SourceCallReused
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

impl QuestionAnswerRequest {
    /// Binds a tool call to the exact transcript, question request and answers
    /// it carried, so a reused call identity with other content is not a retry.
    fn fingerprint(&self) -> [u8; 32] {
        let mut digest = sha2::Sha256::new();
        digest.update(b"phoenix-remote-question-answer-request-v1");
        let mut part = |text: &str| {
            digest.update((text.len() as u64).to_be_bytes());
            digest.update(text.as_bytes());
        };
        part(&self.transcript_id);
        part(&self.request_id);
        for (label, entries) in [("answers", &self.answers), ("notes", &self.notes)] {
            part(label);
            part(&entries.len().to_string());
            for (question, text) in entries {
                part(question);
                part(text);
            }
        }
        digest.finalize().into()
    }

    fn source_key(&self) -> phoenix_db::TaskDecisionSourceKey {
        phoenix_db::TaskDecisionSourceKey {
            instance_id: self.caller_instance_id.to_string(),
            transcript_id: self.source.transcript_id.to_string(),
            message_id: self.source.source_call.message_id.0.clone(),
            tool_use_id: self.source.source_call.tool_use_id.0.clone(),
        }
    }
}

fn authority_failure(error: phoenix_db::DbError) -> NativeActionFailure {
    if matches!(error, phoenix_db::DbError::FederationSendAuthorityInactive) {
        NativeActionFailure::from(StatusCode::FORBIDDEN)
    } else {
        native_db_error(error)
    }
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
    // Replay detection, the answer and its receipt all happen under the
    // admission that settles the question, so an overlapping exact retry waits
    // for the first call and then finds its receipt.
    let admission = state
        .runtime
        .mutation_admission(&conversation.id)
        .await
        .map_err(native_db_error)?;
    let _admission_guard = admission.lock().await;
    let conversation = state
        .db
        .get_conversation(&conversation.id)
        .await
        .map_err(native_db_error)?;
    let key = request.source_key();
    let fingerprint = request.fingerprint();
    let message_id = answer_message_id(request.caller_instance_id, &request.source.source_call);
    // A completed retry is answered from its own receipt, before the
    // current-transcript gate: the worker may have moved to a successor since.
    if let Some(receipt) = state
        .db
        .question_answer_receipt(&peer.send_authority, &key)
        .await
        .map_err(authority_failure)?
    {
        if receipt.request_sha256 != fingerprint {
            return Ok(AnswerOutcome::SourceCallReused);
        }
        let answers: HashMap<String, String> = request.answers.clone().into_iter().collect();
        let notes: HashMap<String, String> = request.notes.clone().into_iter().collect();
        if answer_settled(
            &state.db,
            &receipt.target_transcript_id,
            &message_id,
            &request.request_id,
            &answers,
            &notes,
        )
        .await?
        {
            return Ok(AnswerOutcome::Replayed);
        }
        // The earlier attempt claimed but never answered; this call finishes it.
    }
    apply_answer(
        state,
        peer,
        request,
        &conversation,
        &key,
        fingerprint,
        message_id,
    )
    .await
}

/// Whether the answer this call carried is both recorded and settled. The
/// message commits before the state change, so a recorded message with the
/// question still pending is an unfinished answer, not a completed one.
async fn answer_settled(
    db: &Database,
    target_transcript_id: &str,
    message_id: &str,
    request_id: &str,
    answers: &HashMap<String, String>,
    notes: &HashMap<String, String>,
) -> Result<bool, NativeActionFailure> {
    if !db
        .transcript_has_message(target_transcript_id, message_id)
        .await
        .map_err(native_db_error)?
    {
        return Ok(false);
    }
    let target = db
        .get_conversation(target_transcript_id)
        .await
        .map_err(native_db_error)?;
    Ok(check_answer(&target.state, request_id, answers, notes).is_err())
}

/// Claim the call for this request. A claim another request already holds under
/// the same call identity is a reuse, and nothing may be dispatched.
async fn claim_or_reuse(
    db: &Database,
    authority: &phoenix_db::FederationSendAuthority,
    claim: &phoenix_db::QuestionAnswerClaim,
) -> Result<Option<AnswerOutcome>, NativeActionFailure> {
    Ok(
        match db
            .claim_question_answer(authority, claim)
            .await
            .map_err(authority_failure)?
        {
            phoenix_db::QuestionAnswerClaimOutcome::Claimed
            | phoenix_db::QuestionAnswerClaimOutcome::Replay(_) => None,
            phoenix_db::QuestionAnswerClaimOutcome::Conflict(_) => {
                Some(AnswerOutcome::SourceCallReused)
            }
        },
    )
}

#[allow(clippy::too_many_lines)]
async fn apply_answer(
    state: &AppState,
    peer: &PeerAuthenticated,
    request: &QuestionAnswerRequest,
    conversation: &crate::db::Conversation,
    key: &phoenix_db::TaskDecisionSourceKey,
    fingerprint: [u8; 32],
    message_id: String,
) -> Result<AnswerOutcome, NativeActionFailure> {
    let handed = state
        .db
        .caller_was_handed_question(
            &peer.send_authority,
            conversation.product_conversation_id.as_str(),
            &request.request_id,
        )
        .await
        .map_err(authority_failure)?;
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
    if let Some(outcome) = claim_or_reuse(
        &state.db,
        &peer.send_authority,
        &phoenix_db::QuestionAnswerClaim {
            source: key.clone(),
            request_sha256: fingerprint,
            target_transcript_id: conversation.id.clone(),
            question_request_id: request.request_id.clone(),
        },
    )
    .await?
    {
        return Ok(outcome);
    }
    let annotations = (!notes.is_empty()).then(|| {
        notes
            .into_iter()
            .map(|(question, notes)| {
                (
                    question,
                    QuestionAnnotation {
                        preview: None,
                        notes: Some(notes),
                        ..Default::default()
                    },
                )
            })
            .collect()
    });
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
    let service = crate::send_chat_service::SendChatApplicationService::new(
        state.db.clone(),
        state.runtime.clone(),
    );
    let result = service
        .respond_to_question_admitted(
            &conversation.id,
            Some(request_id),
            answers,
            annotations,
            Some(QuestionAnswerSource {
                message_id: message_id.clone(),
                origin,
            }),
        )
        .await;
    let landed = state
        .db
        .transcript_has_message(&conversation.id, &message_id)
        .await
        .map_err(native_db_error)?;
    Ok(match result {
        Ok(()) => AnswerOutcome::Answered,
        Err(_) if landed => AnswerOutcome::Answered,
        Err(error) => {
            state
                .db
                .release_question_answer(key)
                .await
                .map_err(native_db_error)?;
            AnswerOutcome::Refused {
                reason: crate::task_proposal_actions::app_error_text(error),
            }
        }
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_machine::state::{QuestionRequestAuthority, UserQuestion};
    use phoenix_core::domain::db_schema::MessageContent;
    use phoenix_core::domain::instance_identity::{FederationCredentialVerifier, InstanceId};

    const QUESTION: &str = "Which database?";

    #[tokio::test]
    async fn a_recorded_answer_is_settled_only_once_the_question_is_no_longer_pending() {
        let db = Database::open_in_memory().await.unwrap();
        db.create_conversation("asked", "asked", "/tmp", true, None, None)
            .await
            .unwrap();
        let authority = QuestionRequestAuthority::new();
        let request_id = authority.request_id().unwrap().to_string();
        db.update_conversation_state(
            "asked",
            &crate::state_machine::ConvState::AwaitingUserResponse {
                ask_message_id: None,
                tool_use_id: "tool".into(),
                request_authority: authority,
                questions: vec![UserQuestion {
                    question: QUESTION.into(),
                    header: "DB".into(),
                    options: vec![],
                    multi_select: false,
                }],
            },
        )
        .await
        .unwrap();
        let answers = HashMap::from([(QUESTION.to_owned(), "SQLite".to_owned())]);
        let notes = HashMap::new();
        let settled = |message: &'static str| {
            let (db, request_id, answers, notes) = (
                db.clone(),
                request_id.clone(),
                answers.clone(),
                notes.clone(),
            );
            async move {
                answer_settled(&db, "asked", message, &request_id, &answers, &notes)
                    .await
                    .unwrap()
            }
        };
        assert!(!settled("question-answer:1").await, "no message yet");
        db.add_message(
            "question-answer:1",
            "asked",
            &MessageContent::user("SQLite"),
            None,
            None,
        )
        .await
        .unwrap();
        // The message committed but the state change did not: unfinished, not replayed.
        assert!(!settled("question-answer:1").await);
        db.update_conversation_state("asked", &crate::state_machine::ConvState::Idle)
            .await
            .unwrap();
        assert!(settled("question-answer:1").await);
    }

    #[tokio::test]
    async fn a_call_claimed_by_another_request_is_a_reuse_and_dispatches_nothing() {
        let db = Database::open_in_memory().await.unwrap();
        for id in ["first", "second"] {
            db.create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
        }
        let caller = InstanceId::new();
        let verifier = FederationCredentialVerifier::from_bearer(b"peer-credential");
        db.replace_federation_enrollment(caller, &"remote caller".parse().unwrap(), &verifier)
            .await
            .unwrap();
        let authority = phoenix_db::FederationSendAuthority::new(caller, verifier);
        let claim = |target: &str, sha: u8| phoenix_db::QuestionAnswerClaim {
            source: phoenix_db::TaskDecisionSourceKey {
                instance_id: caller.to_string(),
                transcript_id: "coordinator".into(),
                message_id: "assistant".into(),
                tool_use_id: "call".into(),
            },
            request_sha256: [sha; 32],
            target_transcript_id: target.into(),
            question_request_id: "request".into(),
        };
        assert_eq!(
            claim_or_reuse(&db, &authority, &claim("first", 1))
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            claim_or_reuse(&db, &authority, &claim("first", 1))
                .await
                .unwrap(),
            None,
            "the exact request proceeds"
        );
        assert_eq!(
            claim_or_reuse(&db, &authority, &claim("second", 2))
                .await
                .unwrap(),
            Some(AnswerOutcome::SourceCallReused)
        );
    }
}
