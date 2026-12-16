use super::*;
use crate::{
    coordinator_query::{execute_coordinator_query_for, CoordinatorQueryAudience},
    coordinator_scanner::{ScanConnection, ScanProfile},
    MessageContent, UserContent,
};
use phoenix_core::{domain::db_schema::InputOrigin, llm_language::LlmLanguage};
use serde_json::{json, Value};
use std::collections::HashSet;

const LEADS: [(&str, &str); 3] = [
    (
        "Kiln temperature",
        "Which firing temperature uses less power?",
    ),
    ("Bike storage", "Would a vertical rack fit behind the door?"),
    ("Seed swaps", "When should the library host a seed swap?"),
];

async fn user(db: &Database, transcript: &str, id: &str, sequence: i64, text: &str) {
    db.add_message_with_seq_and_origin(
        id,
        transcript,
        sequence,
        &MessageContent::User(UserContent::new(text)),
        None,
        None,
        &InputOrigin::UserApi,
    )
    .await
    .unwrap();
}

async fn tools(db: &Database, ember: &str, first: i64, last: i64) {
    sqlx::query("WITH RECURSIVE n(i) AS (SELECT ?2 UNION ALL SELECT i+1 FROM n WHERE i<?3)
        INSERT INTO messages(message_id, conversation_id, sequence_id, message_type, content, created_at)
        SELECT 'tool-'||i, ?1, 3*i, 'tool', 'not prose', '2025-01-01T00:00:00Z' FROM n ORDER BY i")
        .bind(ember).bind(first).bind(last).execute(db.pool()).await.unwrap();
}

fn topic(title: &str, fragment: &SourceFragment, quote: &str) -> Value {
    json!({"title":title,"candidate_id":null,"claims":[{
        "kind":"lead","posture":"revisit","where_left":quote,
        "why_now":"You said this question was useful, not an assignment.",
        "fragment_id":fragment.id,"quote":quote
    }]})
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn unattended_burst_reaches_three_independent_leads_within_budget() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recap.sqlite");
    let path = path.to_str().unwrap();
    let db = Database::open(path).await.unwrap();
    crate::migrations::run_pending_migrations(db.pool())
        .await
        .unwrap();
    let ember = db
        .get_or_create_coordinator(None, LlmLanguage::default())
        .await
        .unwrap()
        .id;
    let named = db
        .provision_named_coordinator(
            "recap-isolation-fixture",
            "gpt-test",
            LlmLanguage::default(),
            "fixture",
        )
        .await
        .unwrap();
    let named_head: String =
        sqlx::query_scalar("SELECT id FROM conversations WHERE product_conversation_id=?")
            .bind(named.as_str())
            .fetch_one(db.pool())
            .await
            .unwrap();
    user(
        &db,
        &named_head,
        "not-ember",
        10000,
        "This named conversation is not Ember.",
    )
    .await;
    db.ember_topic_set_mode(Mode::On).await.unwrap();
    let mut first = 1;
    for i in 0..12 {
        let last = 800 + 52 * i;
        tools(&db, &ember, first, last).await;
        user(
            &db,
            &ember,
            &format!("source-{i}"),
            3 * last + 1,
            &format!("Useful refinement {i}: defer consideration unless the measurements change."),
        )
        .await;
        first = last + 1;
    }
    tools(&db, &ember, first, 1500).await;
    let long = format!(
        "All three of these suggested questions were useful. {} {} {} {} {}",
        LEADS[0].1,
        "測".repeat(1800),
        LEADS[1].1,
        "栽".repeat(1800),
        LEADS[2].1
    );
    assert!(long.len() > 8192);
    user(&db, &ember, "long-endorsement", 4501, &long).await;

    let initial = db.ember_topic_state(None, 0).await.unwrap();
    assert_eq!(initial.coverage, Coverage::CatchingUp);
    assert!(matches!(
        db.ember_topic_prepare(0, true).await.unwrap(),
        Step::Progress
    ));
    assert_eq!(
        db.ember_topic_state(None, 0).await.unwrap().attempts_today,
        0
    );
    db.pool().close().await;
    let db = Database::open(path).await.unwrap();
    let mut tx = db.pool().begin().await.unwrap();
    assert_eq!(
        seq(&live_checkpoint(&mut tx).await.unwrap().unwrap().position),
        768
    );
    tx.commit().await.unwrap();

    let mut useful = HashSet::new();
    let mut fragments = 0;
    let mut useful_leads = HashSet::new();
    let mut simulated_us = 0;
    // Drive each bounded background quantum using virtual time, without opening the recap.
    loop {
        simulated_us += 250_000;
        assert!(simulated_us < 120_000_000, "worker did not catch up");
        let Step::Ready(batch) = (match db.ember_topic_prepare(simulated_us, true).await.unwrap() {
            Step::Progress => continue,
            Step::Idle => break,
            ready => ready,
        }) else {
            unreachable!()
        };
        assert!(batch
            .batch
            .fragments
            .iter()
            .all(|f| f.message_id != "not-ember"));
        let mut proposals = Vec::new();
        for f in &batch.batch.fragments {
            fragments += 1;
            useful.insert(f.message_id.clone());
            for (title, quote) in LEADS {
                if f.text.contains(quote) {
                    assert!(
                        f.text
                            .contains("All three of these suggested questions were useful")
                            || f.opening_context.as_deref().is_some_and(|context| context
                                .contains("All three of these suggested questions were useful"))
                    );
                    assert!(useful_leads.insert(title));
                    proposals.push(topic(title, f, quote));
                }
            }
        }
        let bytes =
            serde_json::to_vec(&batch.batch).unwrap().len() + super::super::INSTRUCTIONS.len();
        let attempt = db
            .ember_topic_reserve(*batch, bytes, simulated_us)
            .await
            .unwrap()
            .unwrap();
        db.ember_topic_finish(
            attempt,
            Ok(serde_json::from_value(json!({"topics":proposals})).unwrap()),
            ScanMetrics {
                elapsed_ms: 10,
                usage: None,
            },
            simulated_us,
        )
        .await
        .unwrap();
    }
    let recap = db.ember_topic_state(None, simulated_us).await.unwrap();
    assert_eq!(recap.coverage, Coverage::CaughtUp);
    assert_eq!(useful.len(), 13);
    assert_eq!(recap.topics.len(), 3);
    assert!((1..=8).contains(&recap.attempts_today));
    let mut distinct_spans = HashSet::new();
    for card in &recap.topics {
        assert_eq!(card.posture, Posture::Revisit);
        let claim = &card.claims[0];
        assert_eq!(claim.kind, ClaimKind::Lead);
        assert_eq!(claim.source.transcript_id, ember);
        assert_eq!(claim.source.message_id, "long-endorsement");
        assert_eq!(
            long.get(claim.source.start..claim.source.end).unwrap(),
            claim.text
        );
        assert!(distinct_spans.insert(claim.source.start));
    }
    for _ in 0..3 {
        assert!(matches!(
            db.ember_topic_prepare(simulated_us, true).await.unwrap(),
            Step::Idle
        ));
    }
    assert_eq!(
        db.ember_topic_state(None, simulated_us)
            .await
            .unwrap()
            .attempts_today,
        recap.attempts_today
    );
    for sql in [
        "SELECT count(*) FROM coordinator_scan_attempts",
        "SELECT count(*) FROM coordinator_tracking_items",
    ] {
        let count: i64 = sqlx::query_scalar(sql).fetch_one(db.pool()).await.unwrap();
        assert_eq!(count, 0, "shadow touched baseline: {sql}");
    }
    let baseline = db
        .prepare_coordinator_scan(
            Some(&ScanProfile {
                connection: ScanConnection::Codex,
                endpoint_hash: [1; 32],
                prompt_hash: [2; 32],
                instruction_bytes: 64,
            }),
            simulated_us,
        )
        .await
        .established()
        .unwrap()
        .unwrap();
    // The unchanged scanner can process source, but its output can only express tracking
    // mutations; it cannot publish separate non-assignment recap leads or quiet feedback.
    assert!(matches!(
        baseline,
        crate::coordinator_scanner::ScanPreparation::Ready(_)
    ));
    assert_eq!(recap.input_tokens_today, None);
    println!("1500 tool rows; {} useful message changes / {fragments} fragments; {} attempts / {} input bytes; {}ms simulated; 3 cited leads, 0 requests", useful.len(), recap.attempts_today, recap.input_bytes_today, simulated_us / 1000);
}

#[tokio::test]
async fn recap_and_feedback_are_hidden_from_both_generic_query_audiences() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("private.sqlite");
    let path = file.to_str().unwrap();
    let db = Database::open(path).await.unwrap();
    crate::migrations::run_pending_migrations(db.pool())
        .await
        .unwrap();
    for audience in [
        CoordinatorQueryAudience::Local,
        CoordinatorQueryAudience::Peer,
    ] {
        for table in [
            "ember_topic_feedback",
            "ember_topic_visible",
            "ember_topic_attempts",
        ] {
            assert!(execute_coordinator_query_for(
                path,
                &format!("SELECT count(*) FROM {table}"),
                audience
            )
            .is_err());
        }
        assert!(execute_coordinator_query_for(
            path,
            "SELECT count(*) FROM conversations",
            audience
        )
        .is_ok());
    }
}

#[tokio::test]
async fn unreadable_row_is_a_gap_not_a_barrier_to_the_successor() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = db
        .get_or_create_coordinator(None, LlmLanguage::default())
        .await
        .unwrap()
        .id;
    db.ember_topic_set_mode(Mode::On).await.unwrap();
    user(&db, &ember, "source-gap", 1, "Unreadable fixture").await;
    sqlx::query("UPDATE messages SET content='{' WHERE message_id='source-gap'")
        .execute(db.pool())
        .await
        .unwrap();
    db.update_conversation_state(
        &ember,
        &crate::ConvState::ContextExhausted {
            summary: "Synthetic handoff".into(),
        },
    )
    .await
    .unwrap();
    let crate::ContinueOutcome::Created(next) = db.continue_conversation(&ember).await.unwrap()
    else {
        panic!("expected Ember successor")
    };
    user(
        &db,
        &next.id,
        "successor-lead",
        10,
        "Would a new source help?",
    )
    .await;
    let mut batch = None;
    for t in 0..6 {
        if let Step::Ready(prepared) = db.ember_topic_prepare(t, true).await.unwrap() {
            batch = Some(prepared);
            break;
        }
    }
    let batch = batch.expect("successor was blocked by unreadable predecessor");
    assert!(batch
        .batch
        .fragments
        .iter()
        .any(|f| f.message_id == "successor-lead"));
    let proposal = batch
        .batch
        .fragments
        .iter()
        .find(|f| f.message_id == "successor-lead")
        .map(|f| topic("New source", f, &f.text))
        .unwrap();
    let attempt = db
        .ember_topic_reserve(*batch, 100, 10)
        .await
        .unwrap()
        .unwrap();
    db.ember_topic_finish(
        attempt,
        Ok(serde_json::from_value(json!({"topics":[proposal]})).unwrap()),
        ScanMetrics {
            elapsed_ms: 1,
            usage: None,
        },
        11,
    )
    .await
    .unwrap();
    let recap = db.ember_topic_state(None, 12).await.unwrap();
    assert_eq!(recap.unavailable_rows, 1);
    assert_eq!(recap.coverage, Coverage::SourceUnavailable);
    assert_eq!(recap.topics[0].claims[0].source.transcript_id, next.id);
}

#[tokio::test]
async fn tool_only_seed_advances_when_live_inference_has_no_route_or_spend() {
    for route in [false, true] {
        let db = Database::open_in_memory().await.unwrap();
        let ember = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap()
            .id;
        tools(&db, &ember, 1, 12).await;
        db.ember_topic_set_mode(Mode::On).await.unwrap();
        user(&db, &ember, "live-pending", 40, "Could we revisit this?").await;
        if route {
            sqlx::query(
                "INSERT INTO ember_topic_attempts(reserved_at,input_bytes)
                VALUES (0,100),(0,100),(0,100),(0,100),(0,100),(0,100),(0,100),(0,100)",
            )
            .execute(db.pool())
            .await
            .unwrap();
        }
        assert!(matches!(
            db.ember_topic_prepare(1, route).await.unwrap(),
            Step::Progress
        ));
        let mut tx = db.pool().begin().await.unwrap();
        assert!(seed_checkpoints(&mut tx).await.unwrap().is_empty());
        assert_eq!(
            seq(&live_checkpoint(&mut tx).await.unwrap().unwrap().position),
            36
        );
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn replay_grouped_baseline_and_separate_recap_against_the_same_endorsement() {
    use crate::coordinator_scanner::{
        ScanAction, ScanApplyOutcome, ScanPreparation, ScanQuote, ScanReservation, ScanResult,
    };
    use crate::coordinator_tracking::TrackingKind;

    let db = Database::open_in_memory().await.unwrap();
    let ember = db
        .get_or_create_coordinator(None, LlmLanguage::default())
        .await
        .unwrap()
        .id;
    let text = format!(
        "These three suggested questions were useful: {} {} {}",
        LEADS[0].1, LEADS[1].1, LEADS[2].1
    );
    user(&db, &ember, "shared-endorsement", 1, &text).await;
    db.ember_topic_set_mode(Mode::On).await.unwrap();
    let now = 1_000_000;
    let metrics = || ScanMetrics {
        elapsed_ms: 1,
        usage: None,
    };
    let Step::Ready(batch) = db.ember_topic_prepare(now, true).await.unwrap() else {
        panic!("expected recap source")
    };
    let fragment = &batch.batch.fragments[0];
    let proposals: Vec<_> = LEADS
        .iter()
        .map(|(title, q)| topic(title, fragment, q))
        .collect();
    let bytes = serde_json::to_vec(&batch.batch).unwrap().len() + super::super::INSTRUCTIONS.len();
    let receipt = db
        .ember_topic_reserve(*batch, bytes, now)
        .await
        .unwrap()
        .unwrap();
    db.ember_topic_finish(
        receipt,
        Ok(serde_json::from_value(json!({"topics": proposals})).unwrap()),
        metrics(),
        now,
    )
    .await
    .unwrap();
    assert_eq!(
        db.ember_topic_state(None, now).await.unwrap().topics.len(),
        3
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM coordinator_tracking_items")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);

    let profile = ScanProfile {
        connection: ScanConnection::Codex,
        endpoint_hash: [1; 32],
        prompt_hash: [2; 32],
        instruction_bytes: 64,
    };
    let ScanPreparation::Ready(batch) = db
        .prepare_coordinator_scan(Some(&profile), now)
        .await
        .established()
        .unwrap()
        .unwrap()
    else {
        panic!("expected baseline source")
    };
    let fragment = batch
        .input()
        .fragments
        .iter()
        .find(|f| f.message_id == "shared-endorsement")
        .unwrap();
    let quote = |q: &str| ScanQuote {
        fragment_id: fragment.fragment_id.clone(),
        quotation: q.to_owned(),
    };
    // This fixture reproduces the reported grouping, not a prediction of baseline model quality.
    let result = ScanResult::Complete {
        actions: vec![
            ScanAction::New {
                kind: TrackingKind::Bookmark,
                title: "Kiln and bike storage".into(),
                note: "Two questions were useful".into(),
                resumption: "Revisit if asked".into(),
                quotes: vec![quote(LEADS[0].1), quote(LEADS[1].1)],
            },
            ScanAction::New {
                kind: TrackingKind::Bookmark,
                title: "Seed swaps".into(),
                note: "A useful question".into(),
                resumption: "Revisit if asked".into(),
                quotes: vec![quote(LEADS[2].1)],
            },
        ],
    };
    let bytes = profile.instruction_bytes + serde_json::to_vec(batch.input()).unwrap().len();
    let ScanReservation::Reserved(attempt) = db
        .reserve_coordinator_scan(batch, bytes, now)
        .await
        .established()
        .unwrap()
        .unwrap()
    else {
        panic!("expected baseline reservation")
    };
    let applied = db
        .apply_coordinator_scan(
            &attempt,
            &result,
            ScanMetrics {
                elapsed_ms: 1,
                usage: Some(crate::coordinator_scanner::ScanUsage {
                    input_tokens: None,
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                    output_tokens: Some(100),
                }),
            },
            now,
        )
        .await
        .established()
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            applied,
            ScanApplyOutcome::Applied {
                changed_item_count: 2,
                ..
            }
        ),
        "{applied:?}"
    );
    assert_eq!(
        db.ember_topic_state(None, now).await.unwrap().topics.len(),
        3
    );
}

#[tokio::test]
async fn budget_or_route_deferral_keeps_context_for_a_reply_on_the_next_page() {
    let db = Database::open_in_memory().await.unwrap();
    let ember = db
        .get_or_create_coordinator(None, LlmLanguage::default())
        .await
        .unwrap()
        .id;
    db.ember_topic_set_mode(Mode::On).await.unwrap();
    db.add_message_with_seq_and_origin(
        "three-suggestions",
        &ember,
        1,
        &MessageContent::Agent(vec![phoenix_core::domain::llm_types::ContentBlock::Text {
            text: format!("{} {} {}", LEADS[0].1, LEADS[1].1, LEADS[2].1),
        }]),
        None,
        None,
        &InputOrigin::SystemGenerated,
    )
    .await
    .unwrap();
    tools(&db, &ember, 1, 35).await;
    user(
        &db,
        &ember,
        "endorsement",
        110,
        "Those three questions were useful.",
    )
    .await;
    assert!(matches!(
        db.ember_topic_prepare(0, false).await.unwrap(),
        Step::Idle
    ));
    let Step::Ready(batch) = db.ember_topic_prepare(1, true).await.unwrap() else {
        panic!("history was lost during the deferral")
    };
    assert_eq!(
        batch
            .batch
            .fragments
            .iter()
            .map(|f| f.message_id.as_str())
            .collect::<Vec<_>>(),
        vec!["three-suggestions", "endorsement"]
    );
}
