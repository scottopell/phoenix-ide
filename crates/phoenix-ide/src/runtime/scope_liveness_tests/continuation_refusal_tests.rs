use super::*;

fn refusal() -> String {
    assert_eq!(
        phoenix_db::CONTINUATION_RUN_REFUSAL,
        "Cannot continue: the child may be unavailable to the current parent, or the run may not be the latest run or may not have been accepted by the parent. Re-read the latest owned result, if available, and use its child_id and after_run_id."
    );
    phoenix_db::DbError::SubAgentLifecycleConflict(phoenix_db::CONTINUATION_RUN_REFUSAL.into())
        .to_string()
}

#[tokio::test]
async fn continuation_refuses_authority_lost_after_preflight() {
    for archived_id in ["race-child", "race-parent"] {
        let manager = Arc::new(test_manager().await);
        let db = manager.db();
        let parent = db
            .create_conversation("race-parent", "race-parent", "/tmp", true, None, None)
            .await
            .unwrap();
        continuation_test_child(&manager, &parent.id, "race-child").await;
        let input = ContinueSubagentInput {
            child_id: "race-child".into(),
            after_run_id: "race-child".into(),
            additional_turns: 10,
            instruction: Some("Do not persist this instruction".into()),
        };
        let invocation = phoenix_db::SubAgentSpawnInvocation {
            parent_conversation_id: parent.id.clone(),
            assistant_message_id: "authority-assistant".into(),
            tool_use_id: "authority-call".into(),
            batch_id: "authority-run".into(),
        };
        continuation_test_select(&manager, &invocation, &input).await;
        assert!(db
            .is_sub_agent_continuation_parent(&parent.id, &input.child_id)
            .await
            .unwrap());
        assert!(db
            .sub_agent_terminal_is_accepted(&input.after_run_id)
            .await
            .unwrap());
        let broadcaster = manager.conversation_broadcaster(&input.child_id).await;
        let mut events = broadcaster.subscribe();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        *manager.native_admission_prewrite_barrier.lock().await = Some(Arc::clone(&barrier));
        let pending = tokio::spawn({
            let manager = Arc::clone(&manager);
            let invocation = invocation.clone();
            let input = input.clone();
            let scope = parent.attached_work_scope_id.clone();
            async move { continuation_test_request(&manager, invocation, input, scope).await }
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), barrier.wait())
            .await
            .expect("continuation passed preflight and reached the prewrite barrier");
        db.set_legacy_conversation_archived(archived_id)
            .await
            .unwrap();
        assert!(!db
            .is_sub_agent_continuation_parent(&parent.id, &input.child_id)
            .await
            .unwrap());
        let before = continuation_test_snapshot(db).await;
        barrier.wait().await;
        let response = pending.await.unwrap();
        assert!(
            matches!(response, SubAgentAdmissionResponse::Rejected(ref error) if error == &refusal()),
            "archive {archived_id}: {response:?}"
        );
        assert!(matches!(
            events.try_recv(),
            Ok(SseEvent::ConversationUpdate { .. })
        ));
        let reservation = phoenix_time::timer::timeout(
            std::time::Duration::from_secs(10),
            broadcaster.persisted_message_reservation_authority(),
        )
        .await
        .expect("refused continuation releases its sequence reservation");
        drop(reservation);
        assert_eq!(continuation_test_snapshot(db).await, before);
    }
}

#[tokio::test]
async fn continuation_refuses_latest_active_unaccepted_run() {
    let manager = Arc::new(test_manager().await);
    let db = manager.db();
    let parent = db
        .create_conversation("active-parent", "active-parent", "/tmp", true, None, None)
        .await
        .unwrap();
    continuation_test_child(&manager, &parent.id, "active-child").await;
    let scope = parent.attached_work_scope_id.clone();
    let first_input = ContinueSubagentInput {
        child_id: "active-child".into(),
        after_run_id: "active-child".into(),
        additional_turns: 10,
        instruction: None,
    };
    let first = phoenix_db::SubAgentSpawnInvocation {
        parent_conversation_id: parent.id.clone(),
        assistant_message_id: "active-first-assistant".into(),
        tool_use_id: "active-first-call".into(),
        batch_id: "active-run".into(),
    };
    continuation_test_select(&manager, &first, &first_input).await;
    let mut lifecycle = native_spawn::NativeSpawnLifecycleOwner::new(
        NativeSpawnControl::test_for_batch(&parent.id, &first.batch_id),
    );
    let admission = manager
        .admit_sub_agent_continuation(&first, &first_input, scope.as_ref(), false, &mut lifecycle)
        .await
        .unwrap();
    assert_eq!(admission.run_id, "active-run");
    let claim = db
        .claim_sub_agent_initial_dispatch(&admission.run_id, phoenix_time::utc_now())
        .await;
    assert!(matches!(
        claim,
        phoenix_db::SubAgentInitialDispatchAuthority::Established(
            phoenix_db::SubAgentInitialDispatch {
                outcome: phoenix_db::SubAgentInitialDispatchOutcome::Claimed,
                ..
            }
        )
    ));
    let terminal_and_acceptance: (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT terminal_at_unix_micros, parent_accepted_at_unix_micros FROM sub_agent_runs WHERE run_id = ?1",
    )
    .bind(&admission.run_id)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(terminal_and_acceptance, (None, None));
    let input = ContinueSubagentInput {
        after_run_id: admission.run_id,
        instruction: Some("Do not persist this instruction".into()),
        ..first_input
    };
    let invocation = phoenix_db::SubAgentSpawnInvocation {
        assistant_message_id: "active-next-assistant".into(),
        tool_use_id: "active-next-call".into(),
        batch_id: "forbidden-run".into(),
        ..first
    };
    continuation_test_select(&manager, &invocation, &input).await;
    let before = continuation_test_snapshot(db).await;
    let response = continuation_test_request(&manager, invocation, input, scope).await;
    assert!(
        matches!(response, SubAgentAdmissionResponse::Rejected(ref error) if error == &refusal()),
        "{response:?}"
    );
    assert_eq!(continuation_test_snapshot(db).await, before);
}
