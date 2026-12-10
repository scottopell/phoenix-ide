mod owner_handoff;

use super::*;
use crate::runtime::RuntimeManager;
use phoenix_core::domain::db_schema::{InputOrigin, MessageContent};
use phoenix_core::llm_language::LlmLanguage;
use phoenix_db::{ContinuationDispatchIntent, Database};
use std::sync::Arc;

const SUMMARY: &str = "Retained generated context, not new user authority.";
const SUMMARY_ID: &str = "exhausted-summary";
const WINNER: &str = "winning-opening";

#[test]
fn federated_pending_result_keeps_reservation_time_opening_evidence() {
    let result = FederatedNativeContinueResult::Pending {
        conversation_id: "successor".into(),
        slug: Some("successor".into()),
        opening_message_id: "opening-key".into(),
        dispatch: FederatedNativePendingDispatch::from_parts(
            ContinueConversationStatus::DispatchFailed,
            Some("dispatch failed".into()),
        )
        .unwrap(),
    };

    let (response, opening) = result.into_response_and_opening();

    assert_eq!(response.status, ContinueConversationStatus::DispatchFailed);
    assert_eq!(response.error.as_deref(), Some("dispatch failed"));
    assert_eq!(
        opening,
        FederatedNativeOpeningEvidence::Pending {
            message_id: "opening-key".into()
        }
    );
}

#[test]
fn federated_pending_dispatch_rejects_incoherent_response_matrices() {
    for (status, error) in [
        (ContinueConversationStatus::Accepted, Some("error".into())),
        (
            ContinueConversationStatus::AlreadyExists,
            Some("error".into()),
        ),
        (ContinueConversationStatus::DispatchFailed, None),
        (
            ContinueConversationStatus::DispatchFailed,
            Some(String::new()),
        ),
    ] {
        assert!(FederatedNativePendingDispatch::from_parts(status, error).is_err());
    }
}

#[test]
fn federated_accepted_result_has_one_valid_response_matrix() {
    let result = FederatedNativeContinueResult::Accepted {
        conversation_id: "successor".into(),
        slug: Some("successor".into()),
        opening_message_id: "successor:opening-key".into(),
    };

    let (response, opening) = result.into_response_and_opening();

    assert_eq!(response.status, ContinueConversationStatus::AlreadyExists);
    assert_eq!(response.error, None);
    assert_eq!(
        opening,
        FederatedNativeOpeningEvidence::Accepted {
            message_id: "successor:opening-key".into()
        }
    );
}

#[tokio::test]
async fn reserved_reminder_opening_is_rejected_before_manual_successor_creation() {
    for message_id in ["reminder:reserved", "another-transcript:reminder:reserved"] {
        let provider = Arc::new(OpeningProvider {
            entered: tokio::sync::Notify::new(),
        });
        let registry = Arc::new(phoenix_llm::ModelRegistry::for_test_with_sonnet(provider));
        let f = Fixture::with_registry(registry).await;
        let result = f
            .service()
            .continue_manual(
                &f.predecessor,
                crate::api::ContinueConversationRequest {
                    handoff: SUMMARY.into(),
                    source: crate::api::ContinueHandoffSource::Manual,
                    message_id: message_id.into(),
                    user_agent: None,
                    retry_failed_automatic: false,
                },
            )
            .await;
        let predecessor = f.db.get_conversation(&f.predecessor).await.unwrap();
        assert!(
            predecessor.continued_in_conv_id.is_none(),
            "reserved opening committed an undispatchable successor: {result:?}"
        );
        assert!(f
            .db
            .continuation_dispatch_intent(&f.predecessor)
            .await
            .unwrap()
            .is_none());
        assert!(
            matches!(result, Err(crate::api::handlers::AppError::Conflict(conflict)) if conflict.error_type == "reserved_message_id")
        );
    }
}

#[tokio::test]
async fn existing_manual_successor_ignores_reserved_losing_request_identity() {
    for completed in [false, true] {
        let f = Fixture::new().await;
        let intent = f.reserve().await;
        if completed {
            f.complete(&intent).await;
        }
        let response = f
            .service()
            .continue_manual(
                &f.predecessor,
                crate::api::ContinueConversationRequest {
                    handoff: "losing editor".into(),
                    source: crate::api::ContinueHandoffSource::Manual,
                    message_id: "elsewhere:reminder:ignored".into(),
                    user_agent: None,
                    retry_failed_automatic: false,
                },
            )
            .await
            .unwrap();
        assert_eq!(response.conversation_id, intent.successor_conversation_id);
        assert_eq!(response.status, ContinueConversationStatus::AlreadyExists);
    }
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn automatic_recovery_publishes_link_after_successor_was_reserved() {
    use phoenix_core::domain::product_conversation::{
        AutoContinueOnContextExhaustion, AutomaticContinuationPhase,
    };
    use phoenix_core::domain::sm_state::ContinuationSummaryRequest;

    let f = Fixture::new().await;
    let predecessor = f.db.get_conversation(&f.predecessor).await.unwrap();
    f.db.set_auto_continue_on_context_exhaustion(
        &predecessor.product_conversation_id,
        AutoContinueOnContextExhaustion::Enabled,
    )
    .await
    .unwrap();
    let operation_id = "recovered-reservation-summary";
    f.db.update_conversation_state(
        &f.predecessor,
        &ConvState::AwaitingContinuation {
            request: ContinuationSummaryRequest {
                operation_id: operation_id.into(),
                rejected_tool_calls: Vec::new(),
                attempt: 1,
            },
        },
    )
    .await
    .unwrap();
    let mut summary =
        f.db.get_messages(&f.predecessor)
            .await
            .unwrap()
            .pop()
            .unwrap();
    summary.message_id = "recovered-reservation-summary-message".into();
    summary.sequence_id += 1;
    assert_eq!(
        f.db.commit_continuation(
            &f.predecessor,
            operation_id,
            &summary,
            &ConvState::ContextExhausted {
                summary: SUMMARY.into()
            },
            summary.created_at,
        )
        .await
        .unwrap(),
        phoenix_db::ContinuationCommitOutcome::Applied
    );
    let admission =
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap();
    let (_, intent) =
        f.db.continue_conversation_with_intent(
            &f.predecessor,
            phoenix_db::NewContinuationDispatchIntent {
                message_id: admission.first_message_id,
                handoff: SUMMARY.into(),
                user_agent: None,
                opening_authority: admission.opening_authority,
            },
        )
        .await
        .unwrap();
    let successor_id = intent.unwrap().successor_conversation_id;
    f.db.advance_automatic_continuation(
        &f.predecessor,
        AutomaticContinuationPhase::SuccessorReserved,
    )
    .await
    .unwrap();
    let recovered =
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        recovered.phase,
        AutomaticContinuationPhase::SuccessorReserved
    );
    let mut updates = f
        .runtime
        .conversation_broadcaster(&f.predecessor)
        .await
        .subscribe();

    assert!(f
        .service()
        .drive_admission(&recovered)
        .await
        .expect("reserved recovery dispatches without repeating reservation capacity review"));
    assert_eq!(
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap()
            .phase,
        AutomaticContinuationPhase::DispatchAccepted
    );
    assert_eq!(
        f.db.chain_members_forward(&f.predecessor)
            .await
            .unwrap()
            .len(),
        2
    );

    let mut links = Vec::new();
    while let Ok(event) = updates.try_recv() {
        if let crate::runtime::SseEvent::ConversationUpdate { update, .. } = event {
            links.extend(update.continued_in_conv_id);
        }
    }
    assert!(
        links.contains(&successor_id),
        "recovered reservation must notify predecessor subscribers"
    );
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn failed_automatic_retry_rearms_terminal_unmaterialized_turn_without_replacing_identity() {
    use phoenix_core::domain::product_conversation::{
        AutoContinueOnContextExhaustion, AutomaticContinuationPhase,
    };
    use phoenix_core::domain::sm_state::ContinuationSummaryRequest;

    let provider = Arc::new(OpeningProvider {
        entered: tokio::sync::Notify::new(),
    });
    let registry = Arc::new(phoenix_llm::ModelRegistry::for_test_with_sonnet(provider));
    let f = Fixture::with_registry(registry).await;
    let predecessor = f.db.get_conversation(&f.predecessor).await.unwrap();
    f.db.set_auto_continue_on_context_exhaustion(
        &predecessor.product_conversation_id,
        AutoContinueOnContextExhaustion::Enabled,
    )
    .await
    .unwrap();

    let operation_id = "failed-terminal-unmaterialized-retry";
    f.db.update_conversation_state(
        &f.predecessor,
        &ConvState::AwaitingContinuation {
            request: ContinuationSummaryRequest {
                operation_id: operation_id.into(),
                rejected_tool_calls: Vec::new(),
                attempt: 1,
            },
        },
    )
    .await
    .unwrap();
    let mut summary =
        f.db.get_messages(&f.predecessor)
            .await
            .unwrap()
            .pop()
            .unwrap();
    summary.message_id = "terminal-retry-summary-message".into();
    summary.sequence_id += 1;
    assert_eq!(
        f.db.commit_continuation(
            &f.predecessor,
            operation_id,
            &summary,
            &ConvState::ContextExhausted {
                summary: SUMMARY.into(),
            },
            summary.created_at,
        )
        .await
        .unwrap(),
        phoenix_db::ContinuationCommitOutcome::Applied
    );
    let admission =
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap();
    let user_agent = "phoenix-automatic-continuation";
    let saved_handoff = "Short generated winner.";
    assert_ne!(saved_handoff, SUMMARY);
    let (_, intent) =
        f.db.continue_conversation_with_intent(
            &f.predecessor,
            phoenix_db::NewContinuationDispatchIntent {
                message_id: admission.first_message_id.clone(),
                handoff: saved_handoff.into(),
                user_agent: Some(user_agent.into()),
                opening_authority: admission.opening_authority,
            },
        )
        .await
        .unwrap();
    let intent = intent.unwrap();
    let successor_id = intent.successor_conversation_id.clone();
    f.db.advance_automatic_continuation(
        &f.predecessor,
        AutomaticContinuationPhase::SuccessorReserved,
    )
    .await
    .unwrap();

    let send_chat =
        crate::send_chat_service::SendChatApplicationService::new(f.db.clone(), f.runtime.clone());
    assert!(matches!(
        send_chat
            .send(crate::send_chat_service::SendChatRequest {
                conversation_id: successor_id.clone(),
                origin: InputOrigin::SystemGenerated,
                text: saved_handoff.into(),
                message_id: admission.first_message_id.as_str().into(),
                images: Vec::new(),
                files: Vec::new(),
                user_agent: Some(user_agent.into()),
                expansion_policy:
                    crate::send_chat_service::MessageExpansionPolicy::GeneratedPredecessorContext,
            })
            .await
            .unwrap(),
        crate::send_chat_service::SendChatOutcome::Delivered
    ));
    f.db.advance_automatic_continuation(
        &f.predecessor,
        AutomaticContinuationPhase::OwnershipTransferred,
    )
    .await
    .unwrap();
    f.db.advance_automatic_continuation(
        &f.predecessor,
        AutomaticContinuationPhase::DispatchAccepted,
    )
    .await
    .unwrap();

    let repo = f.db.workflow_repository();
    let authority = phoenix_workflow::ConversationAuthority(successor_id.clone());
    let accepted = repo
        .load_owning_authoritative_turn(&authority)
        .await
        .unwrap()
        .unwrap();
    assert!(accepted.owns_conversation());
    assert_eq!(
        accepted.materialization,
        phoenix_workflow::Materialization::Unmaterialized
    );
    let turn_id = accepted.id;
    let original_generation = accepted.generation;
    let original_key = accepted.client_key.clone();
    let original_prepared = accepted.prepared.clone();
    repo.terminate_authoritative_turn(phoenix_workflow::TurnCommand::Cancel {
        turn_id,
        expected_generation: original_generation,
    })
    .await
    .unwrap();
    let terminal = repo
        .load_authoritative_turn(turn_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        terminal.lifecycle,
        phoenix_workflow::TurnLifecycle::Terminal { .. }
    ));
    assert!(!terminal.owns_conversation());
    assert_eq!(terminal.generation, original_generation + 1);
    assert_eq!(
        terminal.materialization,
        phoenix_workflow::Materialization::Unmaterialized
    );
    assert!(repo
        .load_owning_authoritative_turn(&authority)
        .await
        .unwrap()
        .is_none());
    assert!(matches!(
        f.db.get_conversation(&successor_id).await.unwrap().state,
        ConvState::Idle
    ));

    for _ in 0..phoenix_db::AutomaticContinuationAdmission::MAX_NO_PROGRESS_ATTEMPTS {
        f.db.record_automatic_continuation_no_progress(
            &f.predecessor,
            "synthetic terminal unmaterialized fixture failure",
        )
        .await
        .unwrap();
    }
    let failed =
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(failed.phase, AutomaticContinuationPhase::Failed);
    assert_eq!(
        failed.resume_phase,
        AutomaticContinuationPhase::DispatchAccepted
    );
    assert_eq!(
        failed.no_progress_attempts,
        phoenix_db::AutomaticContinuationAdmission::MAX_NO_PROGRESS_ATTEMPTS
    );
    assert!(failed.last_error.is_some());
    let persisted_intent =
        f.db.continuation_dispatch_intent(&f.predecessor)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(persisted_intent.message_id, intent.message_id);
    assert_eq!(persisted_intent.handoff, intent.handoff);
    assert_eq!(persisted_intent.user_agent.as_deref(), Some(user_agent));
    assert_eq!(persisted_intent.opening_authority, intent.opening_authority);
    assert_eq!(persisted_intent.successor_conversation_id, successor_id);
    assert!(f.db.get_messages(&successor_id).await.unwrap().is_empty());

    let response = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        f.service().retry_pending_opening(&f.predecessor),
    )
    .await
    .expect("automatic failed-opening retry must not deadlock")
    .expect("failed automatic opening retry succeeds for its accepted reservation");
    assert_eq!(response.conversation_id, successor_id);
    assert_eq!(response.status, ContinueConversationStatus::AlreadyExists);
    assert!(response.error.is_none());

    let rearmed = repo
        .load_owning_authoritative_turn(&authority)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rearmed.id, turn_id);
    assert_eq!(rearmed.client_key, original_key);
    assert_eq!(rearmed.prepared, original_prepared);
    assert_eq!(rearmed.generation, terminal.generation + 1);
    assert!(rearmed.owns_conversation());
    assert_eq!(
        rearmed.materialization,
        phoenix_workflow::Materialization::Unmaterialized
    );

    let retried =
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(retried.phase, AutomaticContinuationPhase::DispatchAccepted);
    assert_eq!(
        retried.resume_phase,
        AutomaticContinuationPhase::DispatchAccepted
    );
    assert_eq!(retried.no_progress_attempts, 0);
    assert_eq!(retried.last_error, None);
    assert_eq!(retried.first_message_id, admission.first_message_id);
    assert_eq!(retried.opening_authority, admission.opening_authority);
    let retained_intent =
        f.db.continuation_dispatch_intent(&f.predecessor)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(retained_intent.successor_conversation_id, successor_id);
    assert_eq!(retained_intent.message_id, intent.message_id);
    assert_eq!(retained_intent.opening_authority, intent.opening_authority);
    assert_eq!(retained_intent.handoff, intent.handoff);
    assert_eq!(retained_intent.user_agent, intent.user_agent);
    assert_eq!(
        f.db.chain_members_forward(&f.predecessor)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(f.db.get_messages(&successor_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn saved_opening_retry_requires_capacity_and_retains_generated_intent_and_successor() {
    let f = Fixture::new().await;
    let original = f.reserve().await;
    let error = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        f.service().retry_pending_opening(&f.predecessor),
    )
    .await
    .expect("saved opening capacity review must not reacquire the predecessor mutation lock")
    .expect_err("unknown successor capacity must withhold the generated opening");
    assert!(
        matches!(error, crate::api::handlers::AppError::BadRequest(ref message)
            if message.contains(" is unavailable")),
        "{error:?}"
    );
    assert!(f
        .db
        .get_messages(&original.successor_conversation_id)
        .await
        .unwrap()
        .is_empty());
    let retained =
        f.db.continuation_dispatch_intent(&f.predecessor)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(retained.message_id, original.message_id);
    assert_eq!(retained.handoff, original.handoff);
    assert_eq!(retained.opening_authority, original.opening_authority);
    assert_eq!(
        retained.successor_conversation_id,
        original.successor_conversation_id
    );
    assert_eq!(
        f.db.chain_members_forward(&f.predecessor)
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn generated_saved_opening_with_user_agent_retries_under_generated_authority() {
    let provider = Arc::new(OpeningProvider {
        entered: tokio::sync::Notify::new(),
    });
    let registry = Arc::new(phoenix_llm::ModelRegistry::for_test_with_sonnet(
        provider.clone(),
    ));
    let f = Fixture::with_registry(registry).await;
    f.runtime
        .start_direct_turn_worker()
        .await
        .expect("pending opening fixture direct-turn worker startup");

    let key = "generated-saved-opening";
    let handoff = "Short saved generated context.";
    let user_agent = "saved-client-agent";
    let (outcome, intent) =
        f.db.continue_conversation_with_intent(
            &f.predecessor,
            phoenix_db::NewContinuationDispatchIntent {
                message_id: ClientTurnKey::try_from(key).unwrap(),
                handoff: handoff.into(),
                user_agent: Some(user_agent.into()),
                opening_authority: ContinuationOpeningAuthority::GeneratedPredecessorContext,
            },
        )
        .await
        .unwrap();
    assert!(matches!(outcome, ContinueOutcome::Created(_)));
    let intent = intent.expect("new generated opening is reserved durably");
    assert_eq!(intent.message_id.as_str(), key);
    assert_eq!(intent.handoff, handoff);
    assert_eq!(intent.user_agent.as_deref(), Some(user_agent));
    assert_eq!(
        intent.opening_authority,
        ContinuationOpeningAuthority::GeneratedPredecessorContext
    );
    let successor_id = intent.successor_conversation_id.clone();

    let persisted =
        f.db.continuation_dispatch_intent(&f.predecessor)
            .await
            .unwrap()
            .expect("reserved opening metadata remains persisted before retry");
    assert_eq!(persisted.message_id.as_str(), key);
    assert_eq!(persisted.handoff, handoff);
    assert_eq!(persisted.user_agent.as_deref(), Some(user_agent));
    assert_eq!(
        persisted.opening_authority,
        ContinuationOpeningAuthority::GeneratedPredecessorContext
    );
    assert_eq!(persisted.successor_conversation_id, successor_id);

    let response = f
        .service()
        .retry_pending_opening(&f.predecessor)
        .await
        .expect("saved generated opening metadata must not invalidate its authority");
    assert_eq!(response.conversation_id, successor_id);
    assert_eq!(response.status, ContinueConversationStatus::AlreadyExists);
    assert!(response.error.is_none());
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        provider.entered.notified(),
    )
    .await
    .expect("provider entry follows durable generated opening dispatch");

    let messages = f.db.get_messages(&successor_id).await.unwrap();
    let openings: Vec<_> = messages
        .iter()
        .filter(|message| matches!(message.content, MessageContent::Continuation(_)))
        .collect();
    assert_eq!(openings.len(), 1);
    assert_eq!(openings[0].message_id, format!("{successor_id}:{key}"));
    assert!(matches!(openings[0].origin, InputOrigin::SystemGenerated));
    assert!(f
        .db
        .continuation_dispatch_intent(&f.predecessor)
        .await
        .unwrap()
        .is_none());
}

async fn automatic_admission_with_committed_summary(
    f: &Fixture,
) -> phoenix_db::AutomaticContinuationAdmission {
    use phoenix_core::domain::product_conversation::AutoContinueOnContextExhaustion;
    use phoenix_core::domain::sm_state::ContinuationSummaryRequest;

    f.db.set_auto_continue_on_context_exhaustion(
        &f.product,
        AutoContinueOnContextExhaustion::Enabled,
    )
    .await
    .unwrap();
    let operation_id = "differing-key-recovery-summary";
    f.db.update_conversation_state(
        &f.predecessor,
        &ConvState::AwaitingContinuation {
            request: ContinuationSummaryRequest {
                operation_id: operation_id.into(),
                rejected_tool_calls: Vec::new(),
                attempt: 1,
            },
        },
    )
    .await
    .unwrap();
    let mut summary =
        f.db.get_messages(&f.predecessor)
            .await
            .unwrap()
            .pop()
            .unwrap();
    summary.message_id = "differing-key-recovery-summary-message".into();
    summary.sequence_id += 1;
    assert_eq!(
        f.db.commit_continuation(
            &f.predecessor,
            operation_id,
            &summary,
            &ConvState::ContextExhausted {
                summary: SUMMARY.into(),
            },
            summary.created_at,
        )
        .await
        .unwrap(),
        phoenix_db::ContinuationCommitOutcome::Applied
    );
    f.db.automatic_continuation_admission(&f.predecessor)
        .await
        .unwrap()
        .expect("committed summary and enabled preference admit recovery")
}

#[tokio::test]
async fn recovery_dispatch_uses_persisted_generated_authority_for_differing_key_winner() {
    use phoenix_core::domain::product_conversation::{
        AutomaticContinuationPhase, ContinuationOpeningAuthority,
    };
    use phoenix_core::domain::sm_event::{
        PreparedDirectTurnPayload, SubmittedDirectTurnExpansionPolicy,
    };
    use phoenix_workflow::{ConversationAuthority, Materialization};

    let registry = Arc::new(phoenix_llm::ModelRegistry::for_test_with_sonnet(Arc::new(
        OpeningProvider {
            entered: tokio::sync::Notify::new(),
        },
    )));
    let f = Fixture::with_registry(registry).await;
    let admission = automatic_admission_with_committed_summary(&f).await;
    let winner_key = "persisted-generated-winner";
    let winner_text = "Generated winner's exact handoff.";
    assert_ne!(winner_key, admission.first_message_id.as_str());
    let (_, reserved) =
        f.db.continue_conversation_with_intent(
            &f.predecessor,
            phoenix_db::NewContinuationDispatchIntent {
                message_id: ClientTurnKey::try_from(winner_key).unwrap(),
                handoff: winner_text.into(),
                user_agent: Some("persisted-winner-test".into()),
                opening_authority: ContinuationOpeningAuthority::GeneratedPredecessorContext,
            },
        )
        .await
        .unwrap();
    let reserved = reserved.expect("the differing-key winner is durably reserved");
    let successor_id = reserved.successor_conversation_id;

    assert!(crate::continuation_service::drain_automatic_continuations(f.runtime.clone()).await);
    assert_eq!(
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap()
            .phase,
        AutomaticContinuationPhase::SuccessorReserved
    );
    assert!(crate::continuation_service::drain_automatic_continuations(f.runtime.clone()).await);

    assert!(f.db.get_messages(&successor_id).await.unwrap().is_empty());
    let retained =
        f.db.continuation_dispatch_intent(&f.predecessor)
            .await
            .unwrap()
            .expect("the accepted opening intent remains unmaterialized");
    assert_eq!(retained.message_id.as_str(), winner_key);
    assert_eq!(retained.handoff, winner_text);
    assert_eq!(
        retained.opening_authority,
        ContinuationOpeningAuthority::GeneratedPredecessorContext
    );
    assert_eq!(retained.successor_conversation_id, successor_id);
    assert_eq!(
        f.db.chain_members_forward(&f.predecessor)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap()
            .phase,
        AutomaticContinuationPhase::SuccessorReserved
    );

    let turn =
        f.db.workflow_repository()
            .load_owning_authoritative_turn(&ConversationAuthority(successor_id))
            .await
            .unwrap()
            .expect("the accepted opening owns the successor turn");
    assert_eq!(turn.client_key.as_str(), winner_key);
    assert_eq!(turn.materialization, Materialization::Unmaterialized);
    let prepared = PreparedDirectTurnPayload::from_exact_bytes(turn.prepared.payload()).unwrap();
    assert_eq!(prepared.submitted.message_id, winner_key);
    assert_eq!(prepared.submitted.text, winner_text);
    assert_eq!(prepared.submitted.origin, InputOrigin::SystemGenerated);
    assert_eq!(
        prepared.submitted.expansion_policy,
        SubmittedDirectTurnExpansionPolicy::GeneratedPredecessorContext
    );
    assert_eq!(prepared.delivery.text, winner_text);
    assert_eq!(
        prepared.delivery.llm_text,
        Some(crate::send_chat_service::generated_predecessor_context_projection(winner_text))
    );
    assert_eq!(
        retained.user_agent.as_deref(),
        Some("persisted-winner-test")
    );
}

#[tokio::test]
async fn recovery_dispatch_keeps_differing_key_literal_winner_literal() {
    use phoenix_core::domain::product_conversation::{
        AutomaticContinuationPhase, ContinuationOpeningAuthority,
    };
    use phoenix_core::domain::sm_event::{
        PreparedDirectTurnPayload, SubmittedDirectTurnExpansionPolicy,
    };
    use phoenix_workflow::{ConversationAuthority, Materialization};

    let registry = Arc::new(phoenix_llm::ModelRegistry::for_test_with_sonnet(Arc::new(
        OpeningProvider {
            entered: tokio::sync::Notify::new(),
        },
    )));
    let f = Fixture::with_registry(registry).await;
    let admission = automatic_admission_with_committed_summary(&f).await;
    let winner_key = "persisted-literal-winner";
    let winner_text = "Literal user's exact instruction.";
    assert_ne!(winner_key, admission.first_message_id.as_str());
    let (_, reserved) =
        f.db.continue_conversation_with_intent(
            &f.predecessor,
            phoenix_db::NewContinuationDispatchIntent {
                message_id: ClientTurnKey::try_from(winner_key).unwrap(),
                handoff: winner_text.into(),
                user_agent: None,
                opening_authority: ContinuationOpeningAuthority::UserAuthorizedInstruction,
            },
        )
        .await
        .unwrap();
    let reserved = reserved.expect("the differing-key literal winner is durably reserved");
    let successor_id = reserved.successor_conversation_id;

    assert!(crate::continuation_service::drain_automatic_continuations(f.runtime.clone()).await);
    assert_eq!(
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap()
            .phase,
        AutomaticContinuationPhase::SuccessorReserved
    );
    assert!(crate::continuation_service::drain_automatic_continuations(f.runtime.clone()).await);

    assert!(f.db.get_messages(&successor_id).await.unwrap().is_empty());
    let retained =
        f.db.continuation_dispatch_intent(&f.predecessor)
            .await
            .unwrap()
            .expect("the accepted opening intent remains unmaterialized");
    assert_eq!(retained.message_id.as_str(), winner_key);
    assert_eq!(retained.handoff, winner_text);
    assert_eq!(
        retained.opening_authority,
        ContinuationOpeningAuthority::UserAuthorizedInstruction
    );
    assert_eq!(retained.successor_conversation_id, successor_id);
    assert_eq!(
        f.db.chain_members_forward(&f.predecessor)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        f.db.automatic_continuation_admission(&f.predecessor)
            .await
            .unwrap()
            .unwrap()
            .phase,
        AutomaticContinuationPhase::SuccessorReserved
    );

    let turn =
        f.db.workflow_repository()
            .load_owning_authoritative_turn(&ConversationAuthority(successor_id))
            .await
            .unwrap()
            .expect("the accepted opening owns the successor turn");
    assert_eq!(turn.client_key.as_str(), winner_key);
    assert_eq!(turn.materialization, Materialization::Unmaterialized);
    let prepared = PreparedDirectTurnPayload::from_exact_bytes(turn.prepared.payload()).unwrap();
    assert_eq!(prepared.submitted.message_id, winner_key);
    assert_eq!(prepared.submitted.text, winner_text);
    assert_eq!(prepared.submitted.origin, InputOrigin::UserApi);
    assert_eq!(
        prepared.submitted.expansion_policy,
        SubmittedDirectTurnExpansionPolicy::LiteralText
    );
    assert_eq!(prepared.delivery.text, winner_text);
    assert_eq!(prepared.delivery.llm_text, None);
}

#[tokio::test]
async fn existing_pending_reserved_continuation_intent_retains_its_opening_authority() {
    let f = Fixture::new().await;
    let key = "reminder:historical-opening";
    let (_, intent) =
        f.db.continue_conversation_with_intent(
            &f.predecessor,
            phoenix_db::NewContinuationDispatchIntent {
                message_id: ClientTurnKey::try_from(key).unwrap(),
                handoff: SUMMARY.into(),
                user_agent: None,
                opening_authority: ContinuationOpeningAuthority::UserAuthorizedInstruction,
            },
        )
        .await
        .unwrap();
    let intent = intent.unwrap();
    let response = f
        .service()
        .continue_manual(
            &f.predecessor,
            crate::api::ContinueConversationRequest {
                handoff: "losing editor".into(),
                source: crate::api::ContinueHandoffSource::Manual,
                message_id: "other:reminder:ignored".into(),
                user_agent: None,
                retry_failed_automatic: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(response.conversation_id, intent.successor_conversation_id);
    assert_eq!(response.status, ContinueConversationStatus::AlreadyExists);
    let turn =
        f.db.workflow_repository()
            .load_owning_authoritative_turn(&phoenix_workflow::ConversationAuthority(
                intent.successor_conversation_id,
            ))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(turn.client_key.as_str(), key);
    let opening = phoenix_core::domain::sm_event::PreparedDirectTurnPayload::from_exact_bytes(
        turn.prepared.payload(),
    )
    .unwrap();
    assert_eq!(opening.submitted.origin, InputOrigin::UserApi);
    assert_eq!(opening.submitted.text, SUMMARY);
}

struct Fixture {
    db: Database,
    runtime: Arc<RuntimeManager>,
    source: String,
    predecessor: String,
    product: ProductConversationId,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_registry(Arc::new(phoenix_llm::ModelRegistry::new_empty())).await
    }

    async fn with_registry(registry: Arc<phoenix_llm::ModelRegistry>) -> Self {
        let db = Database::open_in_memory().await.unwrap();
        let source = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let predecessor = db
            .create_conversation(
                "native-continue-target",
                "native-continue-target",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        db.update_conversation_state(
            &predecessor.id,
            &ConvState::ContextExhausted {
                summary: SUMMARY.to_string(),
            },
        )
        .await
        .unwrap();
        db.add_message_with_seq_and_origin(
            SUMMARY_ID,
            &predecessor.id,
            1,
            &MessageContent::continuation(SUMMARY),
            None,
            None,
            &InputOrigin::SystemGenerated,
        )
        .await
        .unwrap();
        let runtime = Arc::new(RuntimeManager::new(
            db.clone(),
            registry,
            crate::platform::PlatformCapability::None {
                details: "native continuation tests".into(),
            },
            Arc::new(crate::tools::mcp::McpClientManager::new()),
            None,
        ));
        Self {
            db,
            runtime,
            source: source.id,
            predecessor: predecessor.id,
            product: predecessor.product_conversation_id,
        }
    }

    fn request(&self, key: &str) -> NativeContinueRequest {
        NativeContinueRequest {
            source_transcript_id: self.source.clone(),
            product_conversation_id: self.product.clone(),
            predecessor_transcript_id: self.predecessor.clone(),
            summary_message_id: SUMMARY_ID.into(),
            first_message_id: ClientTurnKey::try_from(key).unwrap(),
            source_gate_wait: None,
        }
    }

    fn service(&self) -> ContinuationApplicationService {
        ContinuationApplicationService::new(self.runtime.clone())
    }

    async fn reserve(&self) -> ContinuationDispatchIntent {
        let result = self
            .db
            .continue_from_current_coordinator(CurrentCoordinatorContinuationRequest {
                source_transcript_id: &self.source,
                product_conversation_id: &self.product,
                predecessor_transcript_id: &self.predecessor,
                summary_message_id: SUMMARY_ID,
                first_message_id: ClientTurnKey::try_from(WINNER).unwrap(),
            })
            .await
            .established()
            .expect("reservation classified")
            .unwrap();
        assert!(matches!(result.0, ContinueOutcome::Created(_)));
        match result.1 {
            CoordinatorContinuationOpening::Pending(intent) => intent,
            CoordinatorContinuationOpening::Accepted { .. } => panic!("new opening was accepted"),
        }
    }

    async fn complete(&self, intent: &ContinuationDispatchIntent) {
        self.db
            .add_message_with_seq_and_origin(
                WINNER,
                &intent.successor_conversation_id,
                1,
                &MessageContent::continuation(SUMMARY),
                None,
                None,
                &InputOrigin::SystemGenerated,
            )
            .await
            .unwrap();
        assert!(self
            .db
            .continuation_dispatch_intent(&self.predecessor)
            .await
            .unwrap()
            .is_none());
    }

    fn pass(&self) -> ReservationPass {
        ReservationPass {
            owner: Some(self.runtime.acquire_local_authority_pass().unwrap()),
        }
    }

    fn assert_closed_with_owner(&self) {
        assert!(self.runtime.fatal_local_authority_is_latched());
        assert!(self.runtime.acquire_local_authority_pass().is_err());
        assert_eq!(
            self.runtime.fatal_authority_owners_at_first_close(),
            Some(1)
        );
    }
}

#[tokio::test]
async fn established_reservation_success_and_rejection_release_without_closing() {
    let f = Fixture::new().await;
    for value in [Ok::<_, &str>(17), Err("acknowledged rejection")] {
        assert_eq!(
            f.pass()
                .classify(LocalAuthorityResult::DurableFactEstablished(value))
                .unwrap(),
            value
        );
        assert!(!f.runtime.fatal_local_authority_is_latched());
    }
    f.runtime.fence_fatal_local_authority().await;
    assert_eq!(f.runtime.fatal_authority_owners_at_first_close(), Some(0));
}

#[tokio::test]
async fn unclassified_reservation_closes_before_owner_release() {
    let f = Fixture::new().await;
    assert!(f
        .pass()
        .classify::<()>(LocalAuthorityResult::DurableFactUnclassified)
        .is_err());
    f.assert_closed_with_owner();
}

#[tokio::test]
async fn abandoned_reservation_closes_before_owner_release() {
    let f = Fixture::new().await;
    drop(f.pass());
    f.assert_closed_with_owner();
}

#[tokio::test]
async fn detached_reservation_worker_still_classifies_after_requester_is_gone() {
    let f = Fixture::new().await;
    let pass = f.pass();
    let (settle, proceed) = tokio::sync::oneshot::channel();
    let (settled, completion) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(async move {
        proceed.await.unwrap();
        let refused = pass
            .classify::<()>(LocalAuthorityResult::DurableFactUnclassified)
            .is_err();
        settled.send(refused).unwrap();
    });
    drop(worker);
    settle.send(()).unwrap();
    assert!(completion.await.unwrap());
    f.assert_closed_with_owner();
}

#[tokio::test]
async fn reservation_panic_closes_without_an_observing_requester() {
    let f = Fixture::new().await;
    let pass = f.pass();
    let (panic_now, proceed) = tokio::sync::oneshot::channel();
    let mut fatal = f.runtime.fatal_local_authority_receiver();
    let worker = tokio::spawn(async move {
        let _pass = pass;
        proceed.await.unwrap();
        panic!("reservation worker panic");
    });
    drop(worker);
    panic_now.send(()).unwrap();
    fatal.changed().await.unwrap();
    f.assert_closed_with_owner();
}

#[tokio::test]
async fn cancelling_an_armed_reservation_task_closes_before_release() {
    let f = Fixture::new().await;
    let pass = f.pass();
    let (entered, entry) = tokio::sync::oneshot::channel();
    let (_hold, waiting) = tokio::sync::oneshot::channel::<()>();
    let worker = tokio::spawn(async move {
        let _pass = pass;
        entered.send(()).unwrap();
        let _ = waiting.await;
    });
    entry.await.unwrap();
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    f.assert_closed_with_owner();
}

#[tokio::test]
async fn closed_authority_returns_terminal_completion_without_reserving_a_successor() {
    let f = Fixture::new().await;
    drop(f.pass());
    let completion = f
        .service()
        .continue_from_coordinator(f.request("closed-retry"))
        .await;
    assert!(matches!(
        completion,
        NativeContinueCompletion::LocalAuthorityClosed
    ));
    assert!(f
        .db
        .get_conversation(&f.predecessor)
        .await
        .unwrap()
        .continued_in_conv_id
        .is_none());
    assert!(f
        .db
        .continuation_dispatch_intent(&f.predecessor)
        .await
        .unwrap()
        .is_none());
    f.assert_closed_with_owner();
}

#[tokio::test]
async fn completed_opening_replay_after_authority_close_has_no_ordinary_reply() {
    let f = Fixture::new().await;
    let intent = f.reserve().await;
    f.complete(&intent).await;
    drop(f.pass());
    let completion = f
        .service()
        .continue_from_coordinator(f.request("closed-replay"))
        .await;
    assert!(matches!(
        completion,
        NativeContinueCompletion::LocalAuthorityClosed
    ));
    let messages =
        f.db.get_messages(&intent.successor_conversation_id)
            .await
            .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].message_id, WINNER);
    assert_eq!(
        f.db.get_conversation(&f.predecessor)
            .await
            .unwrap()
            .continued_in_conv_id
            .as_deref(),
        Some(intent.successor_conversation_id.as_str())
    );
    f.assert_closed_with_owner();
}

#[tokio::test]
async fn completed_generated_opening_replays_without_a_provider_or_new_successor() {
    let f = Fixture::new().await;
    let intent = f.reserve().await;
    f.complete(&intent).await;
    let result = f
        .service()
        .continue_from_coordinator(f.request("losing-retry-key"))
        .await
        .established()
        .unwrap();
    assert_eq!(result.conversation_id, intent.successor_conversation_id);
    assert!(matches!(
        result.status,
        ContinueConversationStatus::AlreadyExists
    ));
    assert!(result.error.is_none());
    assert_eq!(
        f.db.get_conversation(&f.predecessor)
            .await
            .unwrap()
            .continued_in_conv_id
            .as_deref(),
        Some(result.conversation_id.as_str())
    );
    let messages = f.db.get_messages(&result.conversation_id).await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].message_id, WINNER);
    assert!(!f.runtime.fatal_local_authority_is_latched());
}

#[tokio::test]
async fn pending_replay_requires_current_successor_capacity_and_retains_winning_intent() {
    let f = Fixture::new().await;
    let intent = f.reserve().await;
    let mut predecessor_events = f
        .runtime
        .conversation_broadcaster(&f.predecessor)
        .await
        .subscribe();
    let error = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        f.service()
            .continue_from_coordinator(f.request("losing-retry-key")),
    )
    .await
    .expect("pending capacity review completes without a recursive mutation lock")
    .established()
    .expect_err("empty registry has no provider for capacity review");
    assert!(error.contains(" is unavailable"), "{error}");
    let pending =
        f.db.continuation_dispatch_intent(&f.predecessor)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        pending.successor_conversation_id,
        intent.successor_conversation_id
    );
    assert_eq!(pending.message_id, intent.message_id);
    assert_eq!(pending.handoff, intent.handoff);
    assert_eq!(
        pending.opening_authority,
        ContinuationOpeningAuthority::GeneratedPredecessorContext
    );
    let mut links = Vec::new();
    while let Ok(event) = predecessor_events.try_recv() {
        if let crate::runtime::SseEvent::ConversationUpdate { update, .. } = event {
            links.extend(update.continued_in_conv_id);
        }
    }
    assert_eq!(links, vec![intent.successor_conversation_id.clone()]);
    assert!(f
        .db
        .has_pending_continuation_opening(&intent.successor_conversation_id)
        .await
        .unwrap());
    assert!(pending.user_agent.is_none());
    assert!(f
        .db
        .get_messages(&intent.successor_conversation_id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        f.db.get_conversation(&f.predecessor)
            .await
            .unwrap()
            .continued_in_conv_id
            .as_deref(),
        Some(intent.successor_conversation_id.as_str())
    );
    assert!(!f.runtime.fatal_local_authority_is_latched());
}

struct OpeningProvider {
    entered: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl phoenix_llm::LlmService for OpeningProvider {
    async fn complete(
        &self,
        _request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        self.entered.notify_one();
        Ok(phoenix_llm::LlmResponse {
            provider_replay: None,
            content: Vec::new(),
            end_turn: true,
            usage: phoenix_llm::Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        })
    }

    fn model_id(&self) -> &'static str {
        "claude-sonnet-5-5"
    }
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "preserve the full sequential concurrent-opening integration test and settlement assertions"
)]
async fn fresh_concurrent_requests_dispatch_one_opening_through_exact_turn_settlement() {
    use crate::runtime::SseEvent;
    use phoenix_db::ContinuationOpeningRead;
    use phoenix_workflow::{AcceptedDisposition, Materialization, TurnLifecycle, TurnTerminal};
    use tokio::sync::{broadcast, mpsc, oneshot, Barrier, Semaphore};

    struct CountedProvider {
        entries: mpsc::UnboundedSender<String>,
        release: Semaphore,
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for CountedProvider {
        async fn complete(
            &self,
            request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            self.entries
                .send(request.telemetry.as_ref().unwrap().conversation_id.clone())
                .expect("count every provider entry");
            self.release
                .acquire()
                .await
                .expect("provider release gate stays open")
                .forget();
            Ok(phoenix_llm::LlmResponse {
                provider_replay: None,
                content: Vec::new(),
                end_turn: true,
                usage: phoenix_llm::Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            })
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5-5"
        }
    }

    let (entries, mut entered) = mpsc::unbounded_channel();
    let provider = Arc::new(CountedProvider {
        entries,
        release: Semaphore::new(0),
    });
    let registry = Arc::new(phoenix_llm::ModelRegistry::for_test_with_sonnet(
        provider.clone(),
    ));
    let f = Fixture::with_registry(registry).await;
    f.runtime
        .start_direct_turn_worker()
        .await
        .expect("fresh concurrent fixture direct-turn worker startup");
    let predecessor = f.db.get_conversation(&f.predecessor).await.unwrap();
    assert!(matches!(
        predecessor.state,
        ConvState::ContextExhausted { .. }
    ));
    assert!(predecessor.continued_in_conv_id.is_none());
    let scope_id = predecessor.attached_work_scope_id.as_ref().unwrap();
    let scopes_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes")
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert!(f
        .db
        .continuation_dispatch_intent(&f.predecessor)
        .await
        .unwrap()
        .is_none());
    let source = f.db.get_conversation(&f.source).await.unwrap();
    let source_gate = f
        .runtime
        .lock_product_message_admission(source.product_conversation_id.as_str())
        .await;
    let (left_waiting, left_wait) = oneshot::channel();
    let (right_waiting, right_wait) = oneshot::channel();
    let mut predecessor_events = f
        .runtime
        .conversation_broadcaster(&f.predecessor)
        .await
        .subscribe();
    let mut left_request = f.request("fresh-concurrent-left");
    left_request.source_gate_wait = Some(left_waiting);
    let mut right_request = f.request("fresh-concurrent-right");
    right_request.source_gate_wait = Some(right_waiting);
    let start = Barrier::new(2);
    let left_service = f.service();
    let right_service = f.service();
    let (left, right, ()) =
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(
                async {
                    start.wait().await;
                    left_service.continue_from_coordinator(left_request).await
                },
                async {
                    start.wait().await;
                    right_service.continue_from_coordinator(right_request).await
                },
                async {
                    left_wait.await.expect("left request reached source gate");
                    right_wait.await.expect("right request reached source gate");
                    drop(source_gate);
                },
            )
        })
        .await
        .expect("both concurrent requests finish after source admission");
    let left = left.established().unwrap();
    let right = right.established().unwrap();
    let (created, replayed, winning_key) = match (&left.status, &right.status) {
        (ContinueConversationStatus::Accepted, ContinueConversationStatus::AlreadyExists) => {
            (&left, &right, "fresh-concurrent-left")
        }
        (ContinueConversationStatus::AlreadyExists, ContinueConversationStatus::Accepted) => {
            (&right, &left, "fresh-concurrent-right")
        }
        statuses => panic!("one fresh acceptance and one replay required: {statuses:?}"),
    };
    assert_eq!(created.conversation_id, replayed.conversation_id);
    assert_ne!(created.conversation_id, f.predecessor);
    assert!(created.error.is_none());
    assert!(replayed.error.is_none());
    let successor_id = &created.conversation_id;
    let mut published_links = Vec::new();
    while let Ok(event) = predecessor_events.try_recv() {
        if let SseEvent::ConversationUpdate { update, .. } = event {
            if let Some(link) = update.continued_in_conv_id {
                published_links.push(link);
            }
        }
    }
    assert!(
        !published_links.is_empty(),
        "connected predecessor must learn the committed continuation without reconnect"
    );
    assert!(published_links.iter().all(|link| link == successor_id));
    assert_eq!(
        f.db.get_conversation(&f.predecessor)
            .await
            .unwrap()
            .continued_in_conv_id
            .as_ref(),
        Some(successor_id)
    );

    let provider_conversation =
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), entered.recv())
            .await
            .expect("fresh opening reaches provider")
            .expect("provider entry channel stays open");
    assert_eq!(provider_conversation, *successor_id);
    let mut events = f.runtime.subscribe(successor_id).await.unwrap();
    let successor = f.db.get_conversation(successor_id).await.unwrap();
    assert!(matches!(successor.state, ConvState::LlmRequesting { .. }));
    assert_eq!(successor.product_conversation_id, f.product);
    assert_eq!(
        successor.attached_work_scope_id,
        predecessor.attached_work_scope_id
    );
    assert_eq!(successor.conv_mode, predecessor.conv_mode);
    assert_eq!(successor.runtime_role, predecessor.runtime_role);
    assert_eq!(
        f.db.get_conversation(&f.predecessor)
            .await
            .unwrap()
            .continued_in_conv_id
            .as_deref(),
        Some(successor_id.as_str())
    );
    let members: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE product_conversation_id = ?1")
            .bind(f.product.as_str())
            .fetch_one(f.db.pool())
            .await
            .unwrap();
    assert_eq!(members, 2);
    let scopes_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes")
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(scopes_after, scopes_before);
    let owned_scopes: Vec<String> = sqlx::query_scalar(
        "SELECT work_scope_id FROM product_conversation_work_scopes WHERE product_conversation_id = ?1",
    )
    .bind(f.product.as_str())
    .fetch_all(f.db.pool())
    .await
    .unwrap();
    assert_eq!(owned_scopes, vec![scope_id.as_str().to_string()]);
    let ContinuationOpeningRead::Accepted {
        edge,
        accepted_message_id,
        opening_authority,
        ..
    } = f.db.read_continuation_opening(successor_id).await.unwrap()
    else {
        panic!("fresh opening must be durably accepted before provider entry");
    };
    assert_eq!(edge.product_conversation_id, f.product);
    assert_eq!(edge.predecessor_transcript_row_id, f.predecessor);
    assert_eq!(edge.successor_transcript_row_id, *successor_id);
    assert_eq!(edge.continuation_message_id, SUMMARY_ID);
    assert_eq!(
        opening_authority,
        ContinuationOpeningAuthority::GeneratedPredecessorContext
    );
    assert_eq!(accepted_message_id, format!("{successor_id}:{winning_key}"));
    assert!(f
        .db
        .continuation_dispatch_intent(&f.predecessor)
        .await
        .unwrap()
        .is_none());
    let opening = f.db.get_messages(successor_id).await.unwrap();
    let openings: Vec<_> = opening
        .iter()
        .filter(|m| matches!(m.content, MessageContent::Continuation(_)))
        .collect();
    assert_eq!(openings.len(), 1);
    assert_eq!(openings[0].message_id, accepted_message_id);
    assert!(matches!(openings[0].origin, InputOrigin::SystemGenerated));
    let MessageContent::Continuation(content) = &openings[0].content else {
        unreachable!();
    };
    assert_eq!(content.summary, SUMMARY);
    let workflow = f.db.workflow_repository();
    let turn = workflow
        .load_owning_authoritative_turn(&phoenix_workflow::ConversationAuthority(
            successor_id.clone(),
        ))
        .await
        .unwrap()
        .expect("blocked provider belongs to one admitted turn");
    assert_eq!(turn.conversation.0, *successor_id);
    assert_eq!(turn.client_key.as_str(), winning_key);
    assert_eq!(
        turn.lifecycle,
        TurnLifecycle::Accepted {
            disposition: AcceptedDisposition::Runtime
        }
    );
    assert_eq!(
        turn.materialization,
        Materialization::Materialized {
            message_id: phoenix_workflow::CanonicalMessageId(accepted_message_id.clone())
        }
    );
    let turns: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_turns WHERE conversation_id = ?1")
            .bind(successor_id)
            .fetch_one(f.db.pool())
            .await
            .unwrap();
    assert_eq!(turns, 1);
    loop {
        match events.try_recv() {
            Ok(SseEvent::StateChange {
                state: ConvState::Idle | ConvState::Error { .. },
                ..
            }) => {
                panic!("terminal/error state before provider release");
            }
            Ok(SseEvent::Error { .. }) => panic!("error before provider release"),
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(error) => panic!("pre-release successor event stream failed: {error}"),
        }
    }
    assert!(matches!(
        entered.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    provider.release.add_permits(1);
    let settled_at = phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
        loop {
            match events
                .recv()
                .await
                .expect("successor event stream must not lag or close")
            {
                SseEvent::StateChange {
                    state: ConvState::Idle,
                    state_updated_at,
                    ..
                } => break state_updated_at,
                SseEvent::StateChange {
                    state: ConvState::Error { .. },
                    ..
                }
                | SseEvent::Error { .. } => panic!("fresh turn failed instead of settling"),
                SseEvent::Init { .. }
                | SseEvent::Message { .. }
                | SseEvent::MessageUpdated { .. }
                | SseEvent::StateChange { .. }
                | SseEvent::Token { .. }
                | SseEvent::LlmFirstByte { .. }
                | SseEvent::LlmAttempt { .. }
                | SseEvent::SubAgentActivity { .. }
                | SseEvent::AgentDone { .. }
                | SseEvent::ConversationBecameTerminal { .. }
                | SseEvent::ConversationUpdate { .. }
                | SseEvent::ConversationHardDeleted { .. }
                | SseEvent::BrowserSessionState { .. }
                | SseEvent::BashToolProgress { .. }
                | SseEvent::SteerMessageQueued { .. }
                | SseEvent::SteerMessageCancelled { .. }
                | SseEvent::RateLimitSnapshot { .. }
                | SseEvent::WorkScopeUpdate { .. } => {}
            }
        }
    })
    .await
    .expect("released fresh turn publishes terminal settlement");
    let settled = workflow
        .load_authoritative_turn(turn.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settled.id, turn.id);
    assert_eq!(settled.conversation, turn.conversation);
    assert_eq!(settled.client_key, turn.client_key);
    assert_eq!(settled.materialization, turn.materialization);
    assert_eq!(
        settled.lifecycle,
        TurnLifecycle::Terminal {
            terminal: TurnTerminal::Completed,
            disposition: AcceptedDisposition::Runtime
        }
    );
    let final_conversation = f.db.get_conversation(successor_id).await.unwrap();
    assert!(matches!(final_conversation.state, ConvState::Idle));
    assert_eq!(final_conversation.state_updated_at, settled_at);
    assert!(workflow
        .load_owning_authoritative_turn(&phoenix_workflow::ConversationAuthority(
            successor_id.clone()
        ))
        .await
        .unwrap()
        .is_none());
    let final_messages = f.db.get_messages(successor_id).await.unwrap();
    let final_openings: Vec<_> = final_messages
        .iter()
        .filter(|m| matches!(m.content, MessageContent::Continuation(_)))
        .collect();
    assert_eq!(final_openings.len(), 1);
    assert_eq!(final_openings[0].message_id, accepted_message_id);
    assert!(matches!(
        entered.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn pending_replay_uses_winning_generated_opening_and_dispatches_it_once() {
    let provider = Arc::new(OpeningProvider {
        entered: tokio::sync::Notify::new(),
    });
    let registry = Arc::new(phoenix_llm::ModelRegistry::for_test_with_sonnet(
        provider.clone(),
    ));
    let f = Fixture::with_registry(registry).await;
    f.runtime
        .start_direct_turn_worker()
        .await
        .expect("pending replay fixture direct-turn worker startup");
    let intent = f.reserve().await;
    let predecessor_mutation = f.runtime.mutation_admission(&f.predecessor).await.unwrap();
    let successor_mutation = f
        .runtime
        .mutation_admission(&intent.successor_conversation_id)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&predecessor_mutation, &successor_mutation));
    let mutation = predecessor_mutation.lock().await;
    assert!(successor_mutation.try_lock().is_err());
    drop(mutation);
    let result = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        f.service()
            .continue_from_coordinator(f.request("losing-retry-key")),
    )
    .await
    .expect("shared product mutation gate must not be reacquired")
    .established()
    .unwrap();
    assert_eq!(result.conversation_id, intent.successor_conversation_id);
    assert!(matches!(
        result.status,
        ContinueConversationStatus::AlreadyExists
    ));
    assert!(result.error.is_none());
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        provider.entered.notified(),
    )
    .await
    .expect("provider entry follows durable opening materialization");
    let messages = f.db.get_messages(&result.conversation_id).await.unwrap();
    let openings: Vec<_> = messages
        .iter()
        .filter(|message| matches!(message.content, MessageContent::Continuation(_)))
        .collect();
    assert_eq!(openings.len(), 1);
    assert!(matches!(openings[0].origin, InputOrigin::SystemGenerated));
    assert!(f
        .db
        .continuation_dispatch_intent(&f.predecessor)
        .await
        .unwrap()
        .is_none());
    let second = f
        .service()
        .continue_from_coordinator(f.request("second-losing-retry"))
        .await
        .established()
        .unwrap();
    assert_eq!(second.conversation_id, result.conversation_id);
    assert!(matches!(
        second.status,
        ContinueConversationStatus::AlreadyExists
    ));
    assert!(!f.runtime.fatal_local_authority_is_latched());
}

#[tokio::test]
async fn stale_coordinator_is_refused_even_for_a_completed_opening() {
    let f = Fixture::new().await;
    let intent = f.reserve().await;
    f.complete(&intent).await;
    f.db.update_conversation_state(
        &f.source,
        &ConvState::ContextExhausted {
            summary: "Coordinator rotation".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        f.db.continue_conversation(&f.source).await.unwrap(),
        ContinueOutcome::Created(_)
    ));
    let error = f
        .service()
        .continue_from_coordinator(f.request("stale-retry"))
        .await
        .established()
        .err()
        .unwrap();
    assert_eq!(
        error,
        phoenix_db::DbError::CurrentCoordinatorRequired.to_string()
    );
    assert_eq!(
        f.db.get_messages(&intent.successor_conversation_id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(!f.runtime.fatal_local_authority_is_latched());
}

#[tokio::test]
async fn source_rotation_while_waiting_for_source_gate_rejects_completed_replay() {
    let f = Fixture::new().await;
    let intent = f.reserve().await;
    f.complete(&intent).await;
    let source_product =
        f.db.get_conversation(&f.source)
            .await
            .unwrap()
            .product_conversation_id;
    let source_gate = f
        .runtime
        .lock_product_message_admission(source_product.as_str())
        .await;
    let (observed, waiting) = tokio::sync::oneshot::channel();
    let mut request = f.request("rotation-race-retry");
    request.source_gate_wait = Some(observed);
    let service = f.service();
    let worker = tokio::spawn(async move { service.continue_from_coordinator(request).await });
    waiting
        .await
        .expect("initial current-source validation completed before waiting on gate");
    f.db.update_conversation_state(
        &f.source,
        &ConvState::ContextExhausted {
            summary: "rotation before gate acquisition".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        f.db.continue_conversation(&f.source).await.unwrap(),
        ContinueOutcome::Created(_)
    ));
    drop(source_gate);
    let error = worker.await.unwrap().established().err().unwrap();
    assert_eq!(
        error,
        phoenix_db::DbError::CurrentCoordinatorRequired.to_string()
    );
    assert_eq!(
        f.db.get_messages(&intent.successor_conversation_id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(!f.runtime.fatal_local_authority_is_latched());
}

#[tokio::test]
async fn coordinator_self_rotation_is_a_nonfatal_preflight_refusal() {
    let f = Fixture::new().await;
    let mut request = f.request("self-rotation");
    request.product_conversation_id =
        f.db.get_conversation(&f.source)
            .await
            .unwrap()
            .product_conversation_id;
    request.predecessor_transcript_id = f.source.clone();
    let error = f
        .service()
        .continue_from_coordinator(request)
        .await
        .established()
        .err()
        .unwrap();
    assert_eq!(
        error,
        "native Continue cannot rotate its Coordinator source"
    );
    assert!(f
        .db
        .get_conversation(&f.source)
        .await
        .unwrap()
        .continued_in_conv_id
        .is_none());
    assert!(f
        .db
        .get_conversation(&f.predecessor)
        .await
        .unwrap()
        .continued_in_conv_id
        .is_none());
    assert!(!f.runtime.fatal_local_authority_is_latched());
}
