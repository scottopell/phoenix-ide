//! Wait events on `terminal_and_waits_v2` subscriptions, producer and consumer side.

use super::*;
use phoenix_core::domain::sm_state::{ConvState, QuestionRequestAuthority, UserQuestion};

fn real_now() -> i64 {
    phoenix_time::utc_now().timestamp_micros()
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
    // Production order: the wait is appended before its state write, while the persisted
    // projection still classifies the source as terminally completed.
    sqlx::query("UPDATE conversations SET state = ?1, state_kind = ?3 WHERE id = ?2")
        .bind(serde_json::to_string(&ConvState::Idle).unwrap())
        .bind(&f.source.id)
        .bind(crate::conv_state_kind(&ConvState::Idle))
        .execute(f.db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO federation_terminal_current(product_id, source_transcript_id, outcome) VALUES (?1, ?2, 'completed')")
        .bind(f.source.product_conversation_id.as_str())
        .bind(&f.source.id)
        .execute(f.db.pool())
        .await
        .unwrap();
    let mut probe = f.db.pool.begin().await.unwrap();
    let persisted =
        crate::federation_subscriptions::snapshot_tx(&mut probe, &f.source.product_conversation_id)
            .await
            .unwrap();
    probe.rollback().await.unwrap();
    assert_eq!(
        persisted.state,
        SubscriptionCurrentState::Terminal {
            outcome: TerminalFactOutcome::Completed
        },
        "the persisted projection alone would report completion"
    );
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
                .unwrap();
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

async fn wait_remote(db: &Database) -> RemoteSubscription {
    let remote = remote_fixture(db).await;
    db.mark_remote_subscription_enrolled(
        &remote.reference,
        remote.subscription_id,
        EventProfile::TerminalAndWaitsV2,
    )
    .await
    .unwrap();
    let remote = db
        .remote_subscription_for_product(&remote.reference)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remote.event_profile, EventProfile::TerminalAndWaitsV2);
    remote
}

fn remote_event(sequence: i64, body: SubscriptionEventBody) -> SubscriptionEvent {
    SubscriptionEvent {
        event_id: Uuid::new_v4(),
        sequence: cursor(sequence).unwrap(),
        source_transcript_id: TranscriptConversationId::parse("remote-worker").unwrap(),
        occurred_at_us: NOW + sequence,
        body,
    }
}

/// Task wait, terminal fact, question wait: the v2 order a remote worker produces.
fn mixed_events() -> Vec<SubscriptionEvent> {
    vec![
        remote_event(
            1,
            SubscriptionEventBody::TaskApprovalWait {
                occurrence_id: "remote-approval".into(),
            },
        ),
        remote_event(
            2,
            SubscriptionEventBody::Terminal {
                occurrence: occurrence("remote-turn"),
                outcome: TerminalFactOutcome::Completed,
            },
        ),
        remote_event(
            3,
            SubscriptionEventBody::QuestionWait {
                occurrence_id: "remote-question".into(),
            },
        ),
    ]
}

async fn consumer_rows(db: &Database) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT json_array('a', admission_id, kind, after_cursor, through_cursor, suppression_reason, authorization_requested, authorization_id, accepted_transcript_id) AS row FROM federation_remote_admissions
         UNION ALL SELECT json_array('f', admission_id, event_id, occurrence_kind, occurrence_id, occurrence_generation, source_transcript_id, outcome, occurred_at_us) FROM federation_received_facts
         UNION ALL SELECT json_array('s', subscription_id, state, admitted_cursor, event_profile) FROM federation_remote_subscriptions
         ORDER BY row",
    )
    .fetch_all(db.pool())
    .await
    .unwrap()
}

async fn admitted(db: &Database, remote: &RemoteSubscription) -> i64 {
    db.remote_subscription_by_id(remote.reference.instance_id, remote.subscription_id)
        .await
        .unwrap()
        .unwrap()
        .admitted_cursor
        .get()
}

/// Waits stage and deduplicate like terminal facts; a conflicting or out-of-profile replay
/// fails without mutation; the cursor moves only when a wait is accepted, across restart.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn consumer_stages_waits_once_rejects_conflicts_and_advances_only_on_acceptance() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory
        .path()
        .join("waits.sqlite")
        .to_string_lossy()
        .into_owned();
    let db = open_migrated(&path).await;
    let target = coordinator(&db).await;
    let remote = wait_remote(&db).await;
    let replay = SubscriptionEventReplay::Facts {
        events: mixed_events(),
    };
    db.stage_remote_replay(&remote, &replay).await.unwrap();
    db.stage_remote_replay(&remote, &replay).await.unwrap();
    let staged = db.pending_remote_notifications(&remote).await.unwrap();
    let SubscriptionEventReplay::Facts { events } = &replay else {
        unreachable!()
    };
    assert_eq!(
        staged
            .iter()
            .map(|note| note.content.clone())
            .collect::<Vec<_>>(),
        events.iter().map(fact).collect::<Vec<_>>()
    );
    assert_eq!(admitted(&db, &remote).await, 0);
    let baseline = consumer_rows(&db).await;

    let mut changed_class = events[0].clone();
    changed_class.body = SubscriptionEventBody::QuestionWait {
        occurrence_id: "remote-approval".into(),
    };
    let mut changed_id = events[2].clone();
    changed_id.body = SubscriptionEventBody::QuestionWait {
        occurrence_id: "other-question".into(),
    };
    let mut changed_transcript = events[0].clone();
    changed_transcript.source_transcript_id = TranscriptConversationId::parse("other").unwrap();
    for conflicting in [
        vec![changed_class],
        vec![events[0].clone(), events[1].clone(), changed_id],
        vec![changed_transcript],
    ] {
        assert!(db
            .stage_remote_replay(
                &remote,
                &SubscriptionEventReplay::Facts {
                    events: conflicting
                }
            )
            .await
            .is_err());
        assert_eq!(consumer_rows(&db).await, baseline);
    }
    let mut stale = remote.clone();
    stale.event_profile = EventProfile::TerminalV1;
    assert!(db.stage_remote_replay(&stale, &replay).await.is_err());
    assert!(db
        .mark_remote_subscription_enrolled(
            &remote.reference,
            remote.subscription_id,
            EventProfile::TerminalV1,
        )
        .await
        .is_err());
    assert_eq!(consumer_rows(&db).await, baseline);

    let v1 = remote_fixture(&db).await;
    db.mark_remote_subscription_enrolled(
        &v1.reference,
        v1.subscription_id,
        EventProfile::TerminalV1,
    )
    .await
    .unwrap();
    let v1 = db
        .remote_subscription_for_product(&v1.reference)
        .await
        .unwrap()
        .unwrap();
    assert!(db.stage_remote_replay(&v1, &replay).await.is_err());
    assert!(db
        .pending_remote_notifications(&v1)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(admitted(&db, &v1).await, 0);

    fixture_authorize(&db, &remote, &staged[0].admission_id).await;
    assert_eq!(
        admitted(&db, &remote).await,
        0,
        "authorization is not acceptance"
    );
    steer(&db, &target, &staged[0].admission_id).await.unwrap();
    assert_eq!(admitted(&db, &remote).await, 1);
    db.pool().close().await;

    let db = open_migrated(&path).await;
    let remote = db
        .remote_subscription_for_product(&remote.reference)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remote.admitted_cursor.get(), 1);
    assert_eq!(remote.event_profile, EventProfile::TerminalAndWaitsV2);
    let pending = db.pending_remote_notifications(&remote).await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|note| note.admission_id.clone())
            .collect::<Vec<_>>(),
        [
            staged[1].admission_id.clone(),
            staged[2].admission_id.clone()
        ]
    );
    db.stage_remote_replay(
        &remote,
        &SubscriptionEventReplay::Facts {
            events: events[1..].to_vec(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db.pending_remote_notifications(&remote)
            .await
            .unwrap()
            .len(),
        2
    );
    for note in &pending {
        fixture_authorize(&db, &remote, &note.admission_id).await;
        steer(&db, &target, &note.admission_id).await.unwrap();
    }
    assert_eq!(admitted(&db, &remote).await, 3);
    let history = db
        .remote_notification_history(&remote, SubscriptionCursor::START)
        .await
        .unwrap();
    assert!(history.iter().all(|note| matches!(
        note.disposition,
        RemoteNotificationDisposition::Accepted { .. }
    )));
    assert_eq!(history.len(), 3);
}

/// After a gap, unaccepted wait and terminal facts in the prefix settle in order before
/// the gap notification becomes deliverable.
#[tokio::test]
async fn failed_gap_settles_a_mixed_wait_and_terminal_prefix_before_the_gap() {
    let db = Database::open_in_memory().await.unwrap();
    let target = coordinator(&db).await;
    let remote = wait_remote(&db).await;
    db.stage_remote_replay(
        &remote,
        &SubscriptionEventReplay::Facts {
            events: mixed_events(),
        },
    )
    .await
    .unwrap();
    let gap = SubscriptionGap {
        last_acknowledged: SubscriptionCursor::START,
        last_produced: cursor(1030).unwrap(),
        reason: GapReason::EventCount,
        failed_at_us: NOW,
        terminal_evidence_expires_at_us: NOW + TERMINAL_EVIDENCE_LIFETIME_US,
        snapshot: SubscriptionSnapshot {
            transcript_id: TranscriptConversationId::parse("remote-worker").unwrap(),
            state: SubscriptionCurrentState::Nonterminal,
        },
    };
    db.stage_remote_replay(&remote, &SubscriptionEventReplay::Gap { gap: gap.clone() })
        .await
        .unwrap();
    let prefix = db.pending_remote_notifications(&remote).await.unwrap();
    assert_eq!(prefix.len(), 3, "the gap waits behind the staged prefix");
    db.suppress_remote_notification(
        &remote,
        &prefix[0].admission_id,
        RemoteSuppressionReason::EvidenceExpired,
    )
    .await
    .unwrap();
    for note in &prefix[1..] {
        assert!(matches!(
            db.request_remote_notification_authorization(&remote, &note.admission_id)
                .await
                .unwrap(),
            RemoteAuthorizationRequest::TerminalAttempt { .. }
        ));
        let (stable, source) = fixture_navigation(&db, &remote, &note.admission_id).await;
        db.confirm_remote_authorization(
            &remote,
            &note.admission_id,
            Uuid::new_v4(),
            &stable,
            &source,
        )
        .await
        .unwrap();
        steer(&db, &target, &note.admission_id).await.unwrap();
    }
    let pending_gap = db.pending_remote_notifications(&remote).await.unwrap();
    assert_eq!(pending_gap.len(), 1);
    assert!(matches!(
        &pending_gap[0].content,
        RemoteNotificationContent::Gap { gap: stored } if stored == &gap
    ));
    steer(&db, &target, &pending_gap[0].admission_id)
        .await
        .unwrap();
    assert!(db
        .pending_remote_notifications(&remote)
        .await
        .unwrap()
        .is_empty());
}

/// Source end, local unsubscribe and revocation suppress every unaccepted wait.
#[tokio::test]
async fn ending_unsubscribing_or_revoking_suppresses_unaccepted_waits() {
    for end in ["ended", "unsubscribe", "revoked"] {
        let db = Database::open_in_memory().await.unwrap();
        let target = coordinator(&db).await;
        let remote = wait_remote(&db).await;
        db.stage_remote_replay(
            &remote,
            &SubscriptionEventReplay::Facts {
                events: mixed_events(),
            },
        )
        .await
        .unwrap();
        let staged = db.pending_remote_notifications(&remote).await.unwrap();
        fixture_authorize(&db, &remote, &staged[0].admission_id).await;
        steer(&db, &target, &staged[0].admission_id).await.unwrap();
        fixture_authorize(&db, &remote, &staged[1].admission_id).await;
        let remote = db
            .remote_subscription_for_product(&remote.reference)
            .await
            .unwrap()
            .unwrap();
        let expected = match end {
            "ended" => {
                db.stage_remote_replay(
                    &remote,
                    &SubscriptionEventReplay::Ended {
                        reason: SubscriptionEnd::Unsubscribed,
                    },
                )
                .await
                .unwrap();
                RemoteSuppressionReason::SubscriptionEnded
            }
            "unsubscribe" => {
                db.begin_remote_unsubscribe(&remote.reference, remote.subscription_id)
                    .await
                    .unwrap();
                RemoteSuppressionReason::SubscriptionEnded
            }
            _ => {
                db.settle_remote_subscription_revocation(&remote.reference, remote.subscription_id)
                    .await
                    .unwrap();
                RemoteSuppressionReason::TrustRevoked
            }
        };
        assert!(
            db.pending_remote_notifications(&remote)
                .await
                .unwrap()
                .is_empty(),
            "{end}"
        );
        assert!(
            steer(&db, &target, &staged[1].admission_id).await.is_err(),
            "{end}"
        );
        let history = db
            .remote_notification_history(&remote, SubscriptionCursor::START)
            .await
            .unwrap();
        assert!(matches!(
            history[0].disposition,
            RemoteNotificationDisposition::Accepted { .. }
        ));
        for note in &history[1..] {
            assert!(
                matches!(&note.disposition, RemoteNotificationDisposition::Suppressed { reason } if reason == &expected),
                "{end}: {note:?}"
            );
        }
        assert_eq!(admitted(&db, &remote).await, 1, "{end}");
    }
}

#[tokio::test]
async fn new_retry_identities_bind_v2_and_rebind_to_v1_only_before_enrollment() {
    let db = Database::open_in_memory().await.unwrap();
    let remote = remote_fixture(&db).await;
    assert!(!remote.enrolled);
    assert_eq!(remote.event_profile, EventProfile::TerminalAndWaitsV2);

    db.rebind_unenrolled_remote_subscription_to_v1(&remote.reference, remote.subscription_id)
        .await
        .unwrap();
    // Idempotent: a retried downgrade after a lost v1 create response is a no-op.
    db.rebind_unenrolled_remote_subscription_to_v1(&remote.reference, remote.subscription_id)
        .await
        .unwrap();
    // Re-saving the same retry identity keeps its bound profile.
    db.save_remote_subscription(&remote.reference, remote.subscription_id)
        .await
        .unwrap();
    let rebound = db
        .remote_subscription_for_product(&remote.reference)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rebound.event_profile, EventProfile::TerminalV1);

    let enrolled = wait_remote(&db).await;
    assert!(db
        .rebind_unenrolled_remote_subscription_to_v1(&enrolled.reference, enrolled.subscription_id)
        .await
        .is_err());
    assert_eq!(
        db.remote_subscription_for_product(&enrolled.reference)
            .await
            .unwrap()
            .unwrap()
            .event_profile,
        EventProfile::TerminalAndWaitsV2
    );
}
