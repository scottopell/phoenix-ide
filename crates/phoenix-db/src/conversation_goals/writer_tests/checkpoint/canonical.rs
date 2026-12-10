use super::*;
use std::time::Duration as StdDuration;

use phoenix_core::domain::instance_identity::{FederationCredentialVerifier, InstanceId};

async fn receipt_count(db: &Database) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM canonical_tool_round_receipts")
        .fetch_one(db.pool())
        .await
        .unwrap()
}

fn proposal_state(assistant: &Message) -> ConvState {
    use phoenix_core::{
        domain::task_approval::{ProposalOccurrence, ReviewedProposal},
        task_source::{Priority, TaskSource},
    };
    let source = TaskSource::detect("plan.md").unwrap();
    ConvState::AwaitingTaskApproval {
        task_file: "tasks/plan.md".into(),
        title: "Plan".into(),
        priority: Priority::P2,
        plan: "# Exact plan\n".into(),
        reviewed_proposal: Some(ReviewedProposal::capture(
            ProposalOccurrence::capture(&assistant.message_id, "checkpoint-call").unwrap(),
            &source,
            "# Exact plan\n",
        )),
    }
}

fn proposal_round(round: &mut ReportRound) {
    round.assistant.content = MessageContent::Agent(vec![ContentBlock::ToolUse {
        id: "checkpoint-call".into(),
        name: "propose_task".into(),
        input: serde_json::json!({"task_file": "tasks/plan.md"}),
    }]);
    round.state = proposal_state(&round.assistant);
}

async fn saved_proposal(db: &Database, assistant: &Message) -> ConvState {
    db.get_conversation(&assistant.conversation_id)
        .await
        .unwrap()
        .state
}

#[tokio::test]
async fn proposal_checkpoint_commits_and_replays_with_ordinary_and_provider_routes() {
    for provider in [false, true] {
        let (db, _owner, mut round) = report_fixture().await;
        proposal_round(&mut round);
        let result = finalized_result(&round.assistant, &ordinary_result());
        let write = |db: &Database, round: &ReportRound, result: &FinalizedToolResult| {
            let db = db.clone();
            let assistant = round.assistant.clone();
            let state = round.state.clone();
            let result = result.clone();
            let timestamp = round.timestamp;
            let replay = round.replay();
            async move {
                if provider {
                    db.persist_tool_round_state_and_replay(
                        &assistant.conversation_id,
                        &assistant,
                        &[result],
                        &state,
                        timestamp,
                        &replay,
                    )
                    .await
                } else {
                    db.persist_tool_round_and_state(
                        &assistant.conversation_id,
                        &assistant,
                        &[result],
                        &state,
                        timestamp,
                    )
                    .await
                }
            }
        };
        write(&db, &round, &result).await.unwrap();
        assert_eq!(saved_proposal(&db, &round.assistant).await, round.state);
        assert_eq!(receipt_count(&db).await, 1);
        write(&db, &round, &result).await.unwrap();
        assert_eq!(saved_proposal(&db, &round.assistant).await, round.state);
        assert_eq!(receipt_count(&db).await, 1);
        let first = round.state.clone();

        let mut next = round;
        next.assistant.message_id.push_str("-next");
        next.assistant.sequence_id += 2;
        next.timestamp += chrono::Duration::seconds(1);
        next.state = proposal_state(&next.assistant);
        let next_result = finalized_result(&next.assistant, &ordinary_result());
        write(&db, &next, &next_result).await.unwrap();
        assert_eq!(saved_proposal(&db, &next.assistant).await, next.state);
        assert_ne!(first, next.state, "same body must not ABA-match");
        assert_eq!(receipt_count(&db).await, 2);
    }
}

#[tokio::test]
async fn proposal_rejects_foreign_occurrence_and_rolls_back_checkpoint() {
    let (db, _owner, mut round) = report_fixture().await;
    proposal_round(&mut round);
    let result = finalized_result(&round.assistant, &ordinary_result());
    let ConvState::AwaitingTaskApproval {
        reviewed_proposal: Some(reviewed),
        ..
    } = &mut round.state
    else {
        unreachable!()
    };
    reviewed.occurrence.assistant_message_id = "foreign-assistant".into();
    let error = db
        .persist_tool_round_and_state(
            &round.assistant.conversation_id,
            &round.assistant,
            std::slice::from_ref(&result),
            &round.state,
            round.timestamp,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("proposal source"));
    assert_eq!(receipt_count(&db).await, 0);
    let message_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE message_id = ?1")
            .bind(&round.assistant.message_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(message_count, 0);

    let mut legacy = proposal_state(&round.assistant);
    let ConvState::AwaitingTaskApproval {
        reviewed_proposal, ..
    } = &mut legacy
    else {
        unreachable!()
    };
    *reviewed_proposal = None;
    let mut json = serde_json::to_value(&legacy).unwrap();
    json.as_object_mut().unwrap().remove("reviewed_proposal");
    let old: ConvState = serde_json::from_value(json).unwrap();
    assert!(matches!(
        old,
        ConvState::AwaitingTaskApproval {
            reviewed_proposal: None,
            ..
        }
    ));
    db.persist_tool_round_and_state(
        &round.assistant.conversation_id,
        &round.assistant,
        &[result],
        &old,
        round.timestamp,
    )
    .await
    .unwrap();
    assert_eq!(saved_proposal(&db, &round.assistant).await, old);
    assert_eq!(receipt_count(&db).await, 1);
}

#[tokio::test]
async fn foreign_tool_use_cannot_bind_proposal_checkpoint() {
    let (db, _owner, mut round) = report_fixture().await;
    proposal_round(&mut round);
    if let ConvState::AwaitingTaskApproval {
        reviewed_proposal: Some(ref mut reviewed),
        ..
    } = round.state
    {
        reviewed.occurrence.tool_use_id = "foreign-tool-use".into();
    }
    let result = finalized_result(&round.assistant, &ordinary_result());
    let error = db
        .persist_tool_round_and_state(
            &round.assistant.conversation_id,
            &round.assistant,
            &[result],
            &round.state,
            round.timestamp,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("proposal source"));
    assert_eq!(receipt_count(&db).await, 0);
}

#[tokio::test]
async fn proposal_rejects_different_or_malformed_tool_input_on_both_write_routes() {
    for provider in [false, true] {
        for input in [
            serde_json::json!({"task_file": "tasks/other.md"}),
            serde_json::json!({"task_file": 42}),
        ] {
            let (db, _owner, mut round) = report_fixture().await;
            proposal_round(&mut round);
            round.assistant.content = MessageContent::Agent(vec![ContentBlock::ToolUse {
                id: "checkpoint-call".into(),
                name: "propose_task".into(),
                input,
            }]);
            let original = saved_proposal(&db, &round.assistant).await;
            let result = finalized_result(&round.assistant, &ordinary_result());
            let error = if provider {
                db.persist_tool_round_state_and_replay(
                    &round.assistant.conversation_id,
                    &round.assistant,
                    &[result],
                    &round.state,
                    round.timestamp,
                    &round.replay(),
                )
                .await
                .unwrap_err()
            } else {
                db.persist_tool_round_and_state(
                    &round.assistant.conversation_id,
                    &round.assistant,
                    &[result],
                    &round.state,
                    round.timestamp,
                )
                .await
                .unwrap_err()
            };
            assert!(error.to_string().contains("proposal source"));
            assert_eq!(saved_proposal(&db, &round.assistant).await, original);
            let message_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE message_id = ?1")
                    .bind(&round.assistant.message_id)
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
            assert_eq!(message_count, 0);
            assert_eq!(receipt_count(&db).await, 0);
        }
    }
}

#[tokio::test]
async fn proposal_checkpoint_rolls_back_at_canonical_cut() {
    let (db, _owner, mut round) = report_fixture().await;
    proposal_round(&mut round);
    let result = finalized_result(&round.assistant, &ordinary_result());
    let err = db
        .persist_canonical_state_and_replay_input(
            &round.assistant.conversation_id,
            &round.assistant,
            crate::conversation_goals::round::ToolRoundWrite::Finalized(&[result]),
            &round.state,
            round.timestamp,
            None,
            Some(CanonicalCommitCut::BeforeCanonicalCommit),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("injected before canonical commit"));
    assert_ne!(saved_proposal(&db, &round.assistant).await, round.state);
    assert_eq!(receipt_count(&db).await, 0);
}

#[tokio::test]
async fn canonical_goal_report_wakes_federated_waiter_after_commit() {
    let (db, owner, round) = report_fixture().await;
    let caller = InstanceId::new();
    let verifier = FederationCredentialVerifier::from_bearer(b"canonical-goal-waiter");
    db.replace_federation_enrollment(caller, &"canonical goal waiter".parse().unwrap(), &verifier)
        .await
        .unwrap();
    let authority = crate::FederationSendAuthority::new(caller, verifier);
    let waiter_db = db.clone();
    let waiter_owner = owner.clone();
    let waiter = tokio::spawn(async move {
        waiter_db
            .wait_for_federated_goals(
                &authority,
                &waiter_owner,
                GoalVersion::INITIAL,
                CoordinatorGoalWaitRequest::new(
                    GoalVersion::parse(2).unwrap(),
                    StdDuration::from_secs(2),
                )
                .unwrap(),
            )
            .await
    });
    phoenix_time::timer::timeout(StdDuration::from_secs(1), async {
        while db.goal_version_waiter_count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("waiter subscribed");

    let committed = round.commit(&db).await.unwrap();
    assert!(!committed.replayed);
    let result = waiter.await.unwrap().unwrap();
    assert_eq!(result.status(), CoordinatorGoalWaitStatus::Satisfied);
    assert_eq!(
        result.current().unwrap().snapshot().version(),
        GoalVersion::parse(2).unwrap()
    );
}

#[tokio::test]
async fn mixed_pending_round_preserves_nonobject_display_with_duration_atomically() {
    for display in [serde_json::json!(["card", 7]), serde_json::Value::Null] {
        let (db, owner, mut round) = report_fixture().await;
        let MessageContent::Agent(blocks) = &mut round.assistant.content else {
            unreachable!()
        };
        blocks.push(ContentBlock::ToolUse {
            id: "search-call".into(),
            name: "search".into(),
            input: serde_json::json!({}),
        });
        let mut other = ToolResult::success_with_display(
            "search-call".into(),
            "found".into(),
            Some(display.clone()),
        );
        other.duration_ms = Some(23);
        let expected = FinalizedToolResult::new(
            &round.assistant.message_id,
            &round.assistant.conversation_id,
            round.assistant.sequence_id + 2,
            round.assistant.created_at,
            &other,
        );
        assert_eq!(expected.row().display_data, Some(display));
        round.results.push(other.into());
        let before = evidence(&db, &owner, &round).await;
        let error = round
            .cut(&db, CanonicalCommitCut::BeforeCanonicalCommit)
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("injected before canonical commit"));
        assert_eq!(evidence(&db, &owner, &round).await, before);
        assert_eq!(receipt_count(&db).await, 0);
        let committed = round.commit(&db).await.unwrap();
        assert!(!committed.replayed);
        assert_eq!(committed.results.len(), 2);
        assert_result(&committed.results[0], false);
        assert_eq!(
            serde_json::to_value(&committed.results[1]).unwrap(),
            serde_json::to_value(expected.row()).unwrap()
        );
        let retained = evidence(&db, &owner, &round).await;
        assert_eq!(retained["history"].as_array().unwrap().len(), 2);
        assert_eq!(retained["messages"].as_array().unwrap().len(), 3);
        assert!(retained["replay"].is_object());
        assert_eq!(
            retained["state"][0],
            serde_json::to_string(&round.state).unwrap()
        );
        assert_eq!(receipt_count(&db).await, 1);
        let retry = round.commit(&db).await.unwrap();
        assert!(retry.replayed);
        assert_eq!(
            serde_json::to_value(&retry.results).unwrap(),
            serde_json::to_value(&committed.results).unwrap()
        );
        assert_eq!(evidence(&db, &owner, &round).await, retained);
        assert_eq!(receipt_count(&db).await, 1);
    }
}

#[tokio::test]
async fn plain_round_cannot_claim_any_canonical_checkpoint() {
    let (db, owner, mut round) = report_fixture().await;
    terminal::ordinary_round(&mut round);
    let finalized = vec![finalized_result(&round.assistant, &ordinary_result())];
    db.persist_tool_round(
        &round.assistant.conversation_id,
        &round.assistant,
        &finalized,
    )
    .await
    .unwrap();
    let before = evidence(&db, &owner, &round).await;
    assert!(db
        .persist_tool_round_and_state(
            &round.assistant.conversation_id,
            &round.assistant,
            &finalized,
            &round.state,
            round.timestamp
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("retained round has no canonical checkpoint receipt"));
    assert_eq!(evidence(&db, &owner, &round).await, before);
    assert!(db
        .persist_tool_round_state_and_replay(
            &round.assistant.conversation_id,
            &round.assistant,
            &finalized,
            &round.state,
            round.timestamp,
            &round.replay()
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("retained round has no canonical checkpoint receipt"));
    assert_eq!(evidence(&db, &owner, &round).await, before);
    assert!(db
        .persist_goal_tool_round_and_state(&round.checkpoint())
        .await
        .unwrap_err()
        .to_string()
        .contains("retained round has no canonical checkpoint receipt"));
    assert!(round
        .commit(&db)
        .await
        .unwrap_err()
        .to_string()
        .contains("retained round has no canonical checkpoint receipt"));
    assert_eq!(evidence(&db, &owner, &round).await, before);
    assert_eq!(receipt_count(&db).await, 0);
}

#[tokio::test]
async fn report_messages_without_canonical_receipt_cannot_claim_state_or_replay() {
    let (db, owner, round) = report_fixture().await;
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
    crate::conversation_goals::round::write_round_tx(
        &mut tx,
        &round.assistant.conversation_id,
        &round.assistant,
        crate::conversation_goals::round::ToolRoundWrite::Pending {
            execution: round.execution,
            results: &round.results,
        },
        &round.state,
        round.timestamp,
        db.goal_write_policies(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let before = evidence(&db, &owner, &round).await;
    assert!(db
        .persist_goal_tool_round_and_state(&round.checkpoint())
        .await
        .unwrap_err()
        .to_string()
        .contains("retained round has no canonical checkpoint receipt"));
    assert!(round
        .commit(&db)
        .await
        .unwrap_err()
        .to_string()
        .contains("retained round has no canonical checkpoint receipt"));
    assert_eq!(evidence(&db, &owner, &round).await, before);
    assert_eq!(receipt_count(&db).await, 0);
}

#[tokio::test]
async fn nanosecond_retry_refuses_collision_and_preserves_newer_selection() {
    use chrono::Timelike;

    let (db, owner, mut round) = report_fixture().await;
    round.timestamp = round.timestamp.with_nanosecond(123_456_001).unwrap();
    let first = round.commit(&db).await.unwrap();
    let original_timestamp = round.timestamp;
    let committed = evidence(&db, &owner, &round).await;
    assert_eq!(committed["state"][2], original_timestamp.to_rfc3339());
    round.timestamp += Duration::nanoseconds(1);
    assert_eq!(
        round.timestamp.timestamp_micros(),
        original_timestamp.timestamp_micros()
    );
    assert!(round
        .commit(&db)
        .await
        .unwrap_err()
        .to_string()
        .contains("canonical checkpoint command differs"));
    assert_eq!(evidence(&db, &owner, &round).await, committed);
    round.timestamp = original_timestamp;
    assert!(round.commit(&db).await.unwrap().replayed);
    assert_eq!(evidence(&db, &owner, &round).await, committed);
    let newer_state = ConvState::LlmRequesting { attempt: 4 };
    db.update_conversation_state(&round.assistant.conversation_id, &newer_state)
        .await
        .unwrap();
    db.clear_provider_replay_state(&round.assistant.conversation_id)
        .await
        .unwrap();
    let newer = evidence(&db, &owner, &round).await;
    round.timestamp += Duration::nanoseconds(1);
    assert!(round
        .commit(&db)
        .await
        .unwrap_err()
        .to_string()
        .contains("canonical checkpoint command differs"));
    assert_eq!(evidence(&db, &owner, &round).await, newer);
    round.timestamp = original_timestamp;
    let retry = round.commit(&db).await.unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.state, newer_state);
    assert_eq!(
        retry.state_updated_at.to_rfc3339(),
        newer["state"][2].as_str().unwrap()
    );
    assert_eq!(
        serde_json::to_value(&retry.results).unwrap(),
        serde_json::to_value(&first.results).unwrap()
    );
    assert_eq!(evidence(&db, &owner, &round).await, newer);
    assert_eq!(receipt_count(&db).await, 1);
}

#[tokio::test]
async fn exact_canonical_retry_preserves_newer_state_and_private_replay() {
    let (db, owner, round) = report_fixture().await;
    let first = round.commit(&db).await.unwrap();
    assert_eq!(receipt_count(&db).await, 1);
    let newer = ConvState::LlmRequesting { attempt: 4 };
    db.update_conversation_state(&round.assistant.conversation_id, &newer)
        .await
        .unwrap();
    db.clear_provider_replay_state(&round.assistant.conversation_id)
        .await
        .unwrap();
    let before = evidence(&db, &owner, &round).await;
    let retry = round.commit(&db).await.unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.state, newer);
    assert_eq!(
        retry.state_updated_at.to_rfc3339(),
        before["state"][2].as_str().unwrap()
    );
    assert_eq!(
        serde_json::to_value(&retry.results).unwrap(),
        serde_json::to_value(&first.results).unwrap()
    );
    assert_eq!(evidence(&db, &owner, &round).await, before);
    assert_eq!(receipt_count(&db).await, 1);
}

#[tokio::test]
async fn retained_canonical_identity_rejects_changed_state_time_and_replay_command() {
    let (db, owner, mut round) = report_fixture().await;
    round.commit(&db).await.unwrap();
    let before = evidence(&db, &owner, &round).await;
    let state = round.state.clone();
    round.state = ConvState::LlmRequesting { attempt: 7 };
    assert!(round
        .commit(&db)
        .await
        .unwrap_err()
        .to_string()
        .contains("canonical checkpoint command differs"));
    round.state = state;
    round.timestamp += Duration::microseconds(1);
    assert!(round
        .commit(&db)
        .await
        .unwrap_err()
        .to_string()
        .contains("canonical checkpoint command differs"));
    round.timestamp -= Duration::microseconds(1);
    assert!(db
        .persist_goal_tool_round_and_state(&round.checkpoint())
        .await
        .unwrap_err()
        .to_string()
        .contains("canonical checkpoint command differs"));
    assert!(db
        .persist_goal_tool_round_state_and_replay(&round.checkpoint(), &ProviderReplayUpdate::Clear)
        .await
        .unwrap_err()
        .to_string()
        .contains("canonical checkpoint command differs"));
    let altered = ProviderReplayUpdate::Anthropic(
        AnthropicResponseSet::with_public_content(
            AnthropicResponseIdentity {
                response_id: "changed-response".into(),
                model: "checkpoint-model".into(),
            },
            match &round.assistant.content {
                MessageContent::Agent(blocks) => blocks.clone(),
                MessageContent::User(_)
                | MessageContent::Tool(_)
                | MessageContent::System(_)
                | MessageContent::Error(_)
                | MessageContent::Continuation(_)
                | MessageContent::Skill(_) => unreachable!(),
            },
            vec![],
        )
        .unwrap()
        .with_owner_message_id(round.assistant.message_id.clone()),
    );
    assert!(db
        .persist_goal_tool_round_state_and_replay(&round.checkpoint(), &altered)
        .await
        .unwrap_err()
        .to_string()
        .contains("canonical checkpoint command differs"));
    assert_eq!(evidence(&db, &owner, &round).await, before);
    assert_eq!(receipt_count(&db).await, 1);
}

#[tokio::test]
async fn no_replay_command_and_explicit_clear_are_distinct_canonical_identities() {
    let (db, owner, round) = report_fixture().await;
    db.persist_goal_tool_round_and_state(&round.checkpoint())
        .await
        .unwrap();
    let before = evidence(&db, &owner, &round).await;
    assert!(db
        .persist_goal_tool_round_state_and_replay(&round.checkpoint(), &ProviderReplayUpdate::Clear)
        .await
        .unwrap_err()
        .to_string()
        .contains("canonical checkpoint command differs"));
    assert!(
        db.persist_goal_tool_round_and_state(&round.checkpoint())
            .await
            .unwrap()
            .replayed
    );
    assert_eq!(evidence(&db, &owner, &round).await, before);
}

#[tokio::test]
async fn canonical_receipt_rolls_back_before_commit_and_survives_after_commit_failure() {
    for (cut, retained) in [
        (CanonicalCommitCut::BeforeCanonicalCommit, false),
        (CanonicalCommitCut::AfterCanonicalCommit, true),
    ] {
        let (db, owner, round) = report_fixture().await;
        let before = evidence(&db, &owner, &round).await;
        assert!(round.cut(&db, cut).await.is_err());
        assert_eq!(receipt_count(&db).await, i64::from(retained));
        if retained {
            let after = evidence(&db, &owner, &round).await;
            assert!(round.commit(&db).await.unwrap().replayed);
            assert_eq!(evidence(&db, &owner, &round).await, after);
        } else {
            assert_eq!(evidence(&db, &owner, &round).await, before);
            assert!(!round.commit(&db).await.unwrap().replayed);
        }
    }
}

async fn seed_anthropic(db: &Database, round: &ReportRound, set: AnthropicResponseSet) {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
    crate::provider_replay::apply_replay_tx(
        &mut tx,
        &round.assistant.conversation_id,
        &ProviderReplayUpdate::Anthropic(set),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn new_canonical_round_rejects_rewritten_anthropic_response_identity_atomically() {
    for field in ["model", "owner", "private", "public"] {
        let (db, owner, round) = report_fixture().await;
        let ProviderReplayUpdate::Anthropic(mut retained) = round.replay() else {
            unreachable!()
        };
        match field {
            "model" => retained.identity.model = "older-model".into(),
            "owner" => retained.owner_message_id = "older-assistant".into(),
            "private" => retained.private_blocks.clear(),
            "public" => {
                retained.public_content = vec![ContentBlock::Text {
                    text: "older public text".into(),
                }];
            }
            _ => unreachable!(),
        }
        seed_anthropic(&db, &round, retained).await;
        let before = evidence(&db, &owner, &round).await;
        let error = round.commit(&db).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Anthropic response identity differs"),
            "{field}: {error}"
        );
        assert_eq!(evidence(&db, &owner, &round).await, before, "{field}");
        assert_eq!(receipt_count(&db).await, 0);
    }
}

#[tokio::test]
async fn new_canonical_round_accepts_exact_anthropic_identity_without_rewinding_active_head() {
    let (db, owner, round) = report_fixture().await;
    let ProviderReplayUpdate::Anthropic(original) = round.replay() else {
        unreachable!()
    };
    seed_anthropic(&db, &round, original.clone()).await;
    let mut newer = original;
    newer.identity.response_id = "newer-response".into();
    newer.identity.model = "newer-model".into();
    newer.owner_message_id = "newer-assistant".into();
    seed_anthropic(&db, &round, newer).await;
    let before = evidence(&db, &owner, &round).await;
    assert!(!round.commit(&db).await.unwrap().replayed);
    let after = evidence(&db, &owner, &round).await;
    assert_eq!(after["replay_head"], before["replay_head"]);
    assert_eq!(after["replay"], before["replay"]);
    assert_eq!(receipt_count(&db).await, 1);
    assert_eq!(
        after["history"].as_array().unwrap().len(),
        before["history"].as_array().unwrap().len() + 1
    );
}

#[tokio::test]
async fn new_canonical_round_appends_a_new_anthropic_response_identity() {
    let (db, owner, round) = report_fixture().await;
    let ProviderReplayUpdate::Anthropic(mut earlier) = round.replay() else {
        unreachable!()
    };
    earlier.identity.response_id = "earlier-response".into();
    earlier.owner_message_id = "earlier-assistant".into();
    seed_anthropic(&db, &round, earlier.clone()).await;
    assert!(!round.commit(&db).await.unwrap().replayed);
    let replay = db
        .load_provider_replay_state(&round.assistant.conversation_id)
        .await
        .unwrap()
        .unwrap();
    let ProviderReplayUpdate::Anthropic(current) = round.replay() else {
        unreachable!()
    };
    assert_eq!(replay.response_sets, vec![earlier, current.clone()]);
    let after = evidence(&db, &owner, &round).await;
    assert_eq!(after["replay_head"][0], current.identity.model);
    assert_eq!(after["replay_head"][1], current.identity.response_id);
    assert_eq!(receipt_count(&db).await, 1);
}
