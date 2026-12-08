//! Wait events on `terminal_and_waits_v2` subscriptions, producer and consumer side.

use super::*;
use phoenix_core::domain::sm_state::{ConvState, QuestionRequestAuthority, UserQuestion};

fn real_now() -> i64 {
    chrono::Utc::now().timestamp_micros()
}

fn approval(title: &str) -> ConvState {
    ConvState::AwaitingTaskApproval {
        task_file: "tasks/12345-p1-ready--example.md".into(),
        title: title.into(),
        priority: phoenix_core::task_source::Priority::P1,
        plan: "peer-authored plan".into(),
        reviewed_proposal: None,
    }
}

fn question(authority: QuestionRequestAuthority) -> ConvState {
    ConvState::AwaitingUserResponse {
        ask_message_id: None,
        tool_use_id: "tool".into(),
        request_authority: authority,
        questions: vec![UserQuestion {
            question: "peer-authored question".into(),
            header: "Choice".into(),
            options: vec![],
            multi_select: false,
        }],
    }
}

fn events(replay: SubscriptionEventReplay) -> Vec<SubscriptionEvent> {
    match replay {
        SubscriptionEventReplay::Facts { events } => events,
        other @ (SubscriptionEventReplay::Gap { .. } | SubscriptionEventReplay::Ended { .. }) => {
            panic!("events required: {other:?}")
        }
    }
}

fn wait_id(event: &SubscriptionEvent) -> &str {
    match &event.body {
        SubscriptionEventBody::TaskApprovalWait { occurrence_id }
        | SubscriptionEventBody::QuestionWait { occurrence_id } => occurrence_id,
        SubscriptionEventBody::Terminal { .. } => panic!("wait required: {event:?}"),
    }
}

fn fact(event: &SubscriptionEvent) -> SubscriptionEventDelivery {
    SubscriptionEventDelivery::Fact {
        fact: event.clone(),
    }
}

impl Fixture {
    async fn v2() -> Self {
        Self::with_profile(EventProfile::TerminalAndWaitsV2, real_now()).await
    }

    async fn v2_at(now: i64) -> Self {
        Self::with_profile(EventProfile::TerminalAndWaitsV2, now).await
    }

    async fn wait(&self, wait: FederatedWait, occurrence: &str, now: i64) {
        let mut tx = self.db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        append_wait_tx(&mut tx, wait, occurrence, &self.source.id, now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn replay_v2(&self, after: i64, now: i64) -> SubscriptionEventReplay {
        self.db
            .replay_federation_subscription(
                &self.authority,
                self.subscription,
                &self.source.product_conversation_id,
                EventProfile::TerminalAndWaitsV2,
                cursor(after).unwrap(),
                now,
            )
            .await
            .unwrap()
    }

    async fn authorize_v2(
        &self,
        delivery: &SubscriptionEventDelivery,
        now: i64,
    ) -> DbResult<SubscriptionAuthorization> {
        self.db
            .authorize_federation_delivery(
                &self.authority,
                self.subscription,
                &self.source.product_conversation_id,
                EventProfile::TerminalAndWaitsV2,
                delivery,
                now,
            )
            .await
    }

    /// A second peer enrollment holding its own subscription on the same product.
    async fn second_subscriber(
        &self,
        profile: EventProfile,
        now: i64,
    ) -> (FederationSendAuthority, Uuid) {
        let caller = InstanceId::new();
        let verifier = FederationCredentialVerifier::from_bearer(
            PeerBearerCredential::parse(format!("phx_peer_{}", "b".repeat(43)))
                .unwrap()
                .expose()
                .as_bytes(),
        );
        self.db
            .replace_federation_enrollment(caller, &"second".parse().unwrap(), &verifier)
            .await
            .unwrap();
        let authority = send_authority(caller, verifier);
        let subscription = Uuid::new_v4();
        self.db
            .create_federation_subscription(
                &authority,
                subscription,
                &self.source.product_conversation_id,
                profile,
                now,
            )
            .await
            .unwrap();
        (authority, subscription)
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(self.subscription.to_string())
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }
}

/// Real wait entry fans out to wait-profile subscriptions only, with the local
/// occurrence identity, exactly once per occurrence, even when no local watch exists.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn wait_entry_appends_once_per_occurrence_to_wait_profile_subscriptions_only() {
    let f = Fixture::v2().await;
    let (v1_authority, v1_subscription) = f
        .second_subscriber(EventProfile::TerminalV1, real_now())
        .await;
    let v1_replay = |after: i64| {
        let db = &f.db;
        let authority = &v1_authority;
        let product = &f.source.product_conversation_id;
        async move {
            db.replay_v1(
                authority,
                v1_subscription,
                product,
                cursor(after).unwrap(),
                real_now(),
            )
            .await
            .unwrap()
        }
    };

    f.db.update_conversation_state(&f.source.id, &approval("first"))
        .await
        .unwrap();
    f.db.update_conversation_state(&f.source.id, &approval("first"))
        .await
        .unwrap();
    let after_task = events(f.replay_v2(0, real_now()).await);
    assert_eq!(
        after_task.len(),
        1,
        "identical re-persist must not add a wait"
    );
    assert!(matches!(
        after_task[0].body,
        SubscriptionEventBody::TaskApprovalWait { .. }
    ));
    assert_eq!(after_task[0].sequence.get(), 1);
    assert_eq!(after_task[0].source_transcript_id.as_str(), f.source.id);
    assert!(
        uuid(wait_id(&after_task[0])).is_ok(),
        "task waits use an allocated UUID"
    );
    assert_eq!(
        v1_replay(0).await,
        SubscriptionReplay::Facts { events: vec![] },
        "terminal_v1 subscriptions never carry waits"
    );

    let authority = QuestionRequestAuthority::new();
    let request_id = authority.request_id().unwrap().to_string();
    f.db.update_conversation_state(&f.source.id, &question(authority.clone()))
        .await
        .unwrap();
    f.db.update_conversation_state(&f.source.id, &question(authority))
        .await
        .unwrap();
    let both = events(f.replay_v2(0, real_now()).await);
    assert_eq!(both.len(), 2);
    assert_eq!(
        both[1].body,
        SubscriptionEventBody::QuestionWait {
            occurrence_id: request_id
        },
        "question waits reuse the question request id"
    );

    f.db.watch_product_conversation(&f.source.product_conversation_id)
        .await
        .unwrap();
    f.db.update_conversation_state(&f.source.id, &ConvState::Idle)
        .await
        .unwrap();
    f.db.update_conversation_state(&f.source.id, &approval("first"))
        .await
        .unwrap();
    let all = events(f.replay_v2(0, real_now()).await);
    assert_eq!(
        all.len(),
        3,
        "re-entering the same wait is a new occurrence"
    );
    let local: String = sqlx::query_scalar(
        "SELECT source_occurrence_id FROM coordinator_watch_events WHERE source_occurrence_kind = 'task_approval_wait'",
    )
    .fetch_one(f.db.pool())
    .await
    .unwrap();
    assert_eq!(
        wait_id(&all[2]),
        local,
        "federated and local waits share one identity"
    );
    assert_ne!(wait_id(&all[2]), wait_id(&all[0]));
    assert_eq!(
        all.iter()
            .map(|event| event.sequence.get())
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );

    let current: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM federation_terminal_current")
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(current, 0, "waits never install a terminal projection");
    let snapshot =
        f.db.create_federation_subscription(
            &f.authority,
            f.subscription,
            &f.source.product_conversation_id,
            EventProfile::TerminalAndWaitsV2,
            real_now(),
        )
        .await
        .unwrap();
    assert_eq!(snapshot.state, SubscriptionCurrentState::Nonterminal);
    assert_eq!(
        v1_replay(0).await,
        SubscriptionReplay::Facts { events: vec![] }
    );
}

/// Wait and terminal facts share one contiguous sequence and one acknowledgement chain.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn waits_and_terminal_facts_share_sequence_authorization_and_settlement() {
    let f = Fixture::v2_at(NOW).await;
    f.emit("first-terminal", TerminalFactOutcome::Completed, NOW)
        .await;
    f.wait(FederatedWait::TaskApproval, "approval-1", NOW + 1)
        .await;
    f.wait(FederatedWait::TaskApproval, "approval-1", NOW + 2)
        .await;
    f.wait(FederatedWait::Question, "question-1", NOW + 3).await;
    f.emit("second-terminal", TerminalFactOutcome::Failed, NOW + 4)
        .await;
    let replayed = events(f.replay_v2(0, NOW + 4).await);
    assert_eq!(replayed.len(), 4);
    assert_eq!(
        replayed
            .iter()
            .map(|event| event.sequence.get())
            .collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert!(matches!(
        replayed[0].body,
        SubscriptionEventBody::Terminal {
            outcome: TerminalFactOutcome::Completed,
            ..
        }
    ));
    assert_eq!(
        replayed[1].body,
        SubscriptionEventBody::TaskApprovalWait {
            occurrence_id: "approval-1".into()
        }
    );
    assert_eq!(replayed[1].occurred_at_us, NOW + 1);
    assert_eq!(
        replayed[2].body,
        SubscriptionEventBody::QuestionWait {
            occurrence_id: "question-1".into()
        }
    );
    assert!(matches!(
        replayed[3].body,
        SubscriptionEventBody::Terminal {
            outcome: TerminalFactOutcome::Failed,
            ..
        }
    ));

    let skipped =
        f.db.replay_federation_subscription(
            &f.authority,
            f.subscription,
            &f.source.product_conversation_id,
            EventProfile::TerminalAndWaitsV2,
            cursor(2).unwrap(),
            NOW + 5,
        )
        .await;
    assert!(
        skipped.is_err(),
        "acknowledging a wait needs its own authorization"
    );

    assert!(matches!(
        f.authorize_v2(&fact(&replayed[0]), NOW + 5).await.unwrap(),
        SubscriptionAuthorization::Authorized { .. }
    ));
    assert_eq!(events(f.replay_v2(1, NOW + 5).await), replayed[1..]);

    let mut forged = replayed[1].clone();
    forged.body = SubscriptionEventBody::QuestionWait {
        occurrence_id: "approval-1".into(),
    };
    assert_eq!(
        f.authorize_v2(&fact(&forged), NOW + 5).await.unwrap(),
        SubscriptionAuthorization::Refresh,
        "a wait class change is a different fact"
    );
    let mut renamed = replayed[1].clone();
    renamed.body = SubscriptionEventBody::TaskApprovalWait {
        occurrence_id: "approval-2".into(),
    };
    assert_eq!(
        f.authorize_v2(&fact(&renamed), NOW + 5).await.unwrap(),
        SubscriptionAuthorization::Refresh
    );
    let first = f.authorize_v2(&fact(&replayed[1]), NOW + 5).await.unwrap();
    assert!(matches!(
        first,
        SubscriptionAuthorization::Authorized { .. }
    ));
    assert_eq!(
        f.authorize_v2(&fact(&replayed[1]), NOW + 5).await.unwrap(),
        first
    );
    assert!(f.authorize_v2(&fact(&forged), NOW + 5).await.is_err());
    assert_eq!(events(f.replay_v2(2, NOW + 6).await), replayed[2..]);
    assert_eq!(
        f.count("SELECT COUNT(*) FROM federation_terminal_identities WHERE subscription_id = ?1 AND sequence <= 2 AND evidence_release_reason = 'settled'").await,
        2
    );
    assert_eq!(
        f.count("SELECT COUNT(*) FROM federation_terminal_payloads p JOIN federation_terminal_identities i USING(event_id) WHERE i.subscription_id = ?1").await,
        2
    );
}

/// v1 replay and authorize on a v2 subscription fail with a distinct profile error, and the
/// two profiles cannot claim the same subscription identity.
#[tokio::test]
async fn profiles_reject_cross_protocol_calls_and_identity_reuse() {
    let f = Fixture::v2_at(NOW).await;
    f.wait(FederatedWait::Question, "question", NOW).await;
    let wait = events(f.replay_v2(0, NOW).await).remove(0);
    assert!(matches!(
        f.db.replay_v1(
            &f.authority,
            f.subscription,
            &f.source.product_conversation_id,
            SubscriptionCursor::START,
            NOW
        )
        .await,
        Err(DbError::FederationSubscriptionProfileMismatch)
    ));
    assert!(matches!(
        f.db.authorize_federation_delivery(
            &f.authority,
            f.subscription,
            &f.source.product_conversation_id,
            EventProfile::TerminalV1,
            &fact(&wait),
            NOW,
        )
        .await,
        Err(DbError::FederationSubscriptionProfileMismatch)
    ));
    let error =
        f.db.create_v1(
            &f.authority,
            f.subscription,
            &f.source.product_conversation_id,
            NOW,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, DbError::Serialization(message) if message == "subscription binding mismatch"),
        "{error:?}"
    );
    f.db.unsubscribe_federation_subscription(
        &f.authority,
        f.subscription,
        &f.source.product_conversation_id,
    )
    .await
    .unwrap();
    assert!(
        matches!(
            f.db.replay_v1(
                &f.authority,
                f.subscription,
                &f.source.product_conversation_id,
                SubscriptionCursor::START,
                NOW
            )
            .await,
            Err(DbError::FederationSubscriptionProfileMismatch)
        ),
        "ended v2 subscriptions still refuse v1 instead of reporting v1 end"
    );

    let v1 = Fixture::new().await;
    let error = v1
        .db
        .create_federation_subscription(
            &v1.authority,
            v1.subscription,
            &v1.source.product_conversation_id,
            EventProfile::TerminalAndWaitsV2,
            NOW,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, DbError::Serialization(message) if message == "subscription binding mismatch"),
        "{error:?}"
    );
    assert!(matches!(
        v1.db
            .replay_federation_subscription(
                &v1.authority,
                v1.subscription,
                &v1.source.product_conversation_id,
                EventProfile::TerminalAndWaitsV2,
                SubscriptionCursor::START,
                NOW,
            )
            .await,
        Err(DbError::FederationSubscriptionProfileMismatch)
    ));
    v1.wait(FederatedWait::Question, "never-v1", NOW).await;
    assert!(facts(v1.replay(0, NOW).await).is_empty());
}

/// Waits count toward the unacknowledged-event bound; the frozen gap snapshot reports the
/// wait as nonterminal and the frozen wait evidence expires with its terminal neighbours.
#[tokio::test]
async fn waits_count_toward_backlog_bounds_and_expire_with_gap_evidence() {
    let f = Fixture::v2_at(NOW).await;
    let held = approval("held");
    sqlx::query("UPDATE conversations SET state = ?1, state_kind = ?3 WHERE id = ?2")
        .bind(serde_json::to_string(&held).unwrap())
        .bind(&f.source.id)
        .bind(crate::conv_state_kind(&held))
        .execute(f.db.pool())
        .await
        .unwrap();
    let mut tx = f.db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    for n in 0..1025 {
        let kind = if n % 2 == 0 {
            FederatedWait::TaskApproval
        } else {
            FederatedWait::Question
        };
        append_wait_tx(&mut tx, kind, &format!("wait-{n}"), &f.source.id, NOW + n)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let SubscriptionEventReplay::Gap { gap } = f.replay_v2(0, NOW + 1025).await else {
        panic!("wait backlog must freeze a gap")
    };
    assert_eq!(gap.reason, GapReason::EventCount);
    assert_eq!(gap.last_produced.get(), 1025);
    assert_eq!(gap.failed_at_us, NOW + 1024);
    assert_eq!(gap.snapshot.state, SubscriptionCurrentState::Nonterminal);
    assert_eq!(gap.snapshot.transcript_id.as_str(), f.source.id);

    let frozen = f
        .count("SELECT COUNT(*) FROM federation_terminal_payloads p JOIN federation_terminal_identities i USING(event_id) WHERE i.subscription_id = ?1")
        .await;
    assert_eq!(frozen, 1025, "the frozen prefix keeps its wait evidence");
    let first: (String, i64, String, String) = sqlx::query_as(
        "SELECT i.event_id, i.sequence, p.source_transcript_id, p.outcome FROM federation_terminal_identities i JOIN federation_terminal_payloads p USING(event_id) WHERE i.subscription_id = ?1 AND i.sequence = 1",
    )
    .bind(f.subscription.to_string())
    .fetch_one(f.db.pool())
    .await
    .unwrap();
    assert_eq!(first.3, "awaiting_task_approval");
    let wait = SubscriptionEvent {
        event_id: uuid(&first.0).unwrap(),
        sequence: cursor(first.1).unwrap(),
        source_transcript_id: TranscriptConversationId::parse(first.2).unwrap(),
        occurred_at_us: NOW,
        body: SubscriptionEventBody::TaskApprovalWait {
            occurrence_id: "wait-0".into(),
        },
    };
    assert!(matches!(
        f.authorize_v2(&fact(&wait), NOW + 1025).await.unwrap(),
        SubscriptionAuthorization::Authorized { .. }
    ));
    assert_eq!(
        f.authorize_v2(&fact(&wait), gap.terminal_evidence_expires_at_us)
            .await
            .unwrap(),
        SubscriptionAuthorization::EvidenceExpired
    );
    assert_eq!(
        f.count("SELECT COUNT(*) FROM federation_terminal_payloads p JOIN federation_terminal_identities i USING(event_id) WHERE i.subscription_id = ?1").await,
        0
    );
    assert_eq!(
        f.count("SELECT COUNT(*) FROM federation_terminal_identities WHERE subscription_id = ?1 AND evidence_release_reason = 'expired'").await,
        1025
    );
    assert_eq!(
        f.replay_v2(0, gap.terminal_evidence_expires_at_us).await,
        SubscriptionEventReplay::Gap { gap }
    );
}

/// Unsubscribe, revocation, and source close release unacknowledged wait evidence.
#[tokio::test]
async fn subscription_end_releases_unacknowledged_wait_evidence() {
    for end in ["unsubscribe", "revoke", "close"] {
        let f = Fixture::v2_at(NOW).await;
        f.wait(FederatedWait::Question, "pending-question", NOW)
            .await;
        assert_eq!(events(f.replay_v2(0, NOW).await).len(), 1);
        match end {
            "unsubscribe" => {
                f.db.unsubscribe_federation_subscription(
                    &f.authority,
                    f.subscription,
                    &f.source.product_conversation_id,
                )
                .await
                .unwrap()
            }
            "revoke" => {
                sqlx::query(
                    "UPDATE federation_enrollments SET revoked_at_us = created_at_us WHERE id = ?1",
                )
                .bind(f.enrollment.to_string())
                .execute(f.db.pool())
                .await
                .unwrap();
            }
            _ => close_to_history(&f).await,
        }
        assert_eq!(
            f.count("SELECT COUNT(*) FROM federation_terminal_payloads p JOIN federation_terminal_identities i USING(event_id) WHERE i.subscription_id = ?1").await,
            0,
            "{end}"
        );
        let expected = match end {
            "unsubscribe" => "settled",
            "revoke" => "trust_revoked",
            _ => "source_closed",
        };
        let reasons: Vec<String> = sqlx::query_scalar("SELECT evidence_release_reason FROM federation_terminal_identities WHERE subscription_id = ?1")
            .bind(f.subscription.to_string())
            .fetch_all(f.db.pool())
            .await
            .unwrap();
        assert_eq!(reasons, [expected], "{end}");
        f.wait(FederatedWait::Question, "after-end", NOW + 1).await;
        assert_eq!(
            f.count(
                "SELECT COUNT(*) FROM federation_terminal_identities WHERE subscription_id = ?1"
            )
            .await,
            1,
            "{end}: ended subscriptions receive no new waits"
        );
    }
}
