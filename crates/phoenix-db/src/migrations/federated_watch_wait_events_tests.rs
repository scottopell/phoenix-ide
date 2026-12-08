use std::collections::BTreeMap;

use super::run_through_for_test;
use crate::Database;

type Schema = BTreeMap<(String, String), (String, Option<String>)>;

const PROFILE_COLUMN: &str = "event_profile TEXT NOT NULL DEFAULT 'terminal_v1' CHECK(event_profile IN ('terminal_v1','terminal_and_waits_v2'))";
const OLD_KINDS: &str =
    "'direct_turn','steering','seeded_fork','interaction_response','creation','continuation_summary'";
const OLD_OUTCOMES: &str = "CHECK(outcome IN ('completed','failed','cancelled'))";
const NEW_OUTCOMES: &str = "CHECK(outcome IN ('completed','failed','cancelled','awaiting_task_approval','awaiting_user_response'))";

async fn schema(db: &Database) -> Schema {
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT type, name, tbl_name, sql FROM sqlite_schema WHERE name NOT LIKE 'sqlite_stat%'",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    rows.into_iter()
        .map(|(kind, name, table, sql)| {
            (
                (kind, name),
                (
                    table,
                    sql.map(|sql| sql.split_whitespace().collect::<Vec<_>>().join(" ")),
                ),
            )
        })
        .collect()
}

fn widened(old: &str, replacements: &[(&str, &str)]) -> String {
    let mut sql = old.to_owned();
    for (from, to) in replacements {
        assert_eq!(sql.matches(from).count(), 1, "{from} in {old}");
        sql = sql.replacen(from, to, 1);
    }
    sql
}

/// Migration 203 differs from 202 only by the profile columns, the widened and paired
/// CHECKs on the three rebuilt tables, and its new guard triggers. Every other schema
/// object — including the rebuilt delivery-authorization table and every trigger that
/// references a rebuilt table — is byte-identical after whitespace normalization.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn migration_203_changes_only_the_intended_schema_objects() {
    let db = Database::open_in_memory_prefix_for_test(202).await.unwrap();
    let before = schema(&db).await;
    assert_eq!(run_through_for_test(db.pool(), 203).await.unwrap(), 1);
    let after = schema(&db).await;

    let kinds = format!("CHECK(occurrence_kind IN ({OLD_KINDS}))");
    let wide_kinds =
        format!("CHECK(occurrence_kind IN ({OLD_KINDS},'task_approval_wait','question_request'))");
    let table = |name: &str| ("table".to_owned(), name.to_owned());
    let old_sql = |name: &str| before[&table(name)].1.clone().unwrap();
    let mut expected = before.clone();
    for (name, replacements) in [
        (
            "federation_subscriptions",
            vec![(
                "last_contact_at_us >= 0) )",
                format!("last_contact_at_us >= 0) , {PROFILE_COLUMN})"),
            )],
        ),
        (
            "federation_remote_subscriptions",
            vec![(
                "PRIMARY KEY(destination_instance_id, subscription_id)",
                format!("{PROFILE_COLUMN}, PRIMARY KEY(destination_instance_id, subscription_id)"),
            )],
        ),
        (
            "federation_terminal_identities",
            vec![
                (kinds.as_str(), wide_kinds.clone()),
                (
                    "UNIQUE(subscription_id, occurrence_kind",
                    "CHECK(occurrence_kind NOT IN ('task_approval_wait','question_request') OR (generation = 0 AND continuation_state = 'none')), UNIQUE(subscription_id, occurrence_kind".to_owned(),
                ),
            ],
        ),
        (
            "federation_terminal_payloads",
            vec![
                (OLD_OUTCOMES, NEW_OUTCOMES.to_owned()),
                (
                    "CHECK(payload_bytes >= 0) )",
                    "CHECK(payload_bytes >= 0), CHECK(outcome IN ('completed','failed','cancelled') OR context_exhausted = 0) )".to_owned(),
                ),
            ],
        ),
        (
            "federation_received_facts",
            vec![
                (kinds.as_str(), wide_kinds.clone()),
                (OLD_OUTCOMES, NEW_OUTCOMES.to_owned()),
                (
                    "CHECK(occurred_at_us >= 0), FOREIGN KEY",
                    "CHECK(occurred_at_us >= 0), CHECK(CASE occurrence_kind WHEN 'task_approval_wait' THEN outcome = 'awaiting_task_approval' AND occurrence_generation = 0 WHEN 'question_request' THEN outcome = 'awaiting_user_response' AND occurrence_generation = 0 ELSE outcome IN ('completed','failed','cancelled') END), FOREIGN KEY".to_owned(),
                ),
            ],
        ),
    ] {
        let replacements: Vec<(&str, &str)> =
            replacements.iter().map(|(from, to)| (*from, to.as_str())).collect();
        expected.get_mut(&table(name)).unwrap().1 = Some(widened(&old_sql(name), &replacements));
    }
    let added_triggers = [
        (
            "federation_subscription_profile_immutable",
            "federation_subscriptions",
        ),
        (
            "federation_remote_profile_immutable",
            "federation_remote_subscriptions",
        ),
        (
            "federation_event_identity_immutable",
            "federation_terminal_identities",
        ),
        (
            "federation_wait_event_requires_wait_profile",
            "federation_terminal_identities",
        ),
        (
            "federation_event_payload_outcome_pairing",
            "federation_terminal_payloads",
        ),
        (
            "federation_event_payload_outcome_immutable",
            "federation_terminal_payloads",
        ),
        (
            "federation_received_wait_requires_wait_profile",
            "federation_received_facts",
        ),
    ];
    for (name, owner) in added_triggers {
        let key = ("trigger".to_owned(), name.to_owned());
        assert!(!before.contains_key(&key), "{name} predates 203");
        assert_eq!(after[&key].0, owner, "{name}");
        expected.insert(key.clone(), after[&key].clone());
    }
    for (key, value) in &expected {
        assert_eq!(after.get(key), Some(value), "{key:?}");
    }
    assert_eq!(
        after.len(),
        expected.len(),
        "unexpected schema objects after 203"
    );
    let violations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pragma_foreign_key_check")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(violations, 0);
}

const PRESERVED: [&str; 7] = [
    "federation_subscriptions",
    "federation_terminal_identities",
    "federation_terminal_payloads",
    "federation_delivery_authorizations",
    "federation_remote_subscriptions",
    "federation_remote_admissions",
    "federation_received_facts",
];

/// Every 202 column of every row, as JSON arrays ordered by value.
async fn rows(db: &Database, table: &str, columns: &[String]) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT json_array({}) AS row FROM {table} ORDER BY row",
        columns.join(",")
    )))
    .fetch_all(db.pool())
    .await
    .unwrap()
}

async fn columns(db: &Database, table: &str) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
    )))
    .fetch_all(db.pool())
    .await
    .unwrap()
}

async fn populated_202() -> (Database, String) {
    let db = Database::open_in_memory_prefix_for_test(202).await.unwrap();
    let source = db
        .create_conversation("source", "source", "/tmp", true, None, None)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO federation_enrollments
         (id, caller_instance_id, caller_display_name, credential_verifier, created_at_us)
         VALUES ('enrollment', 'peer', 'peer', ?1, 1)",
    )
    .bind("a".repeat(64))
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO federation_subscriptions
         (id, enrollment_id, product_id, last_sequence, acknowledged_through,
          pruned_through, created_at_us, last_contact_at_us)
         VALUES ('source-sub', 'enrollment', ?1, 3, 1, 1, 2, 7)",
    )
    .bind(source.product_conversation_id.as_str())
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::raw_sql(
        "INSERT INTO federation_terminal_identities
         (event_id, subscription_id, occurrence_kind, occurrence_id, generation,
          sequence, continuation_state, evidence_release_reason) VALUES
         ('event-one', 'source-sub', 'direct_turn', 'turn-one', 0, 1, 'none', 'settled'),
         ('event-two', 'source-sub', 'steering', 'turn-two', 2, 2, 'none', NULL),
         ('event-three', 'source-sub', 'creation', 'job', 0, 3, 'awaiting', NULL),
         ('event-four', 'source-sub', 'continuation_summary', 'op', 1, NULL, 'none', NULL);
         INSERT INTO federation_terminal_payloads
         (event_id, source_transcript_id, outcome, context_exhausted, occurred_at_us, payload_bytes)
         VALUES ('event-two', 'transcript-é', 'cancelled', 0, 3, 120),
                ('event-three', 'transcript-二', 'failed', 1, 4, 121),
                ('event-four', 'transcript-4', 'completed', 0, 5, 122);
         INSERT INTO federation_delivery_authorizations
         (authorization_id, subscription_id, after_cursor, through_cursor, kind, event_id)
         VALUES ('source-auth', 'source-sub', 1, 2, 'fact', 'event-two');
         INSERT INTO federation_remote_subscriptions
         (destination_instance_id, subscription_id, product_id, state, admitted_cursor,
          enrolled, last_sync_at_us) VALUES
         ('peer', 'remote-sub', 'remote-product', 'active', 1, 1, 15),
         ('peer', 'pending-sub', 'pending-product', 'active', 0, 0, 0);
         INSERT INTO federation_remote_admissions
         (admission_id, destination_instance_id, subscription_id, kind, after_cursor,
          through_cursor, accepted_transcript_id, authorization_requested, authorization_id)
         VALUES ('federation:accepted', 'peer', 'remote-sub', 'fact', 0, 1,
                 'accepted-transcript', 1, 'accepted-auth'),
                ('federation:pending', 'peer', 'remote-sub', 'fact', 1, 2, NULL, 0, NULL);
         INSERT INTO federation_received_facts
         (admission_id, destination_instance_id, event_id, occurrence_kind, occurrence_id,
          occurrence_generation, source_transcript_id, outcome, occurred_at_us) VALUES
         ('federation:accepted', 'peer', 'remote-one', 'direct_turn', 'turn', 0, 'transcript-é', 'completed', 3),
         ('federation:pending', 'peer', 'remote-two', 'interaction_response', 'i', 4, 'transcript-二', 'failed', 4);",
    )
    .execute(db.pool())
    .await
    .unwrap();
    (db, source.product_conversation_id.to_string())
}

/// Existing rows keep every value; both subscription tables read back as `terminal_v1`.
#[tokio::test]
async fn migration_203_preserves_v1_rows_and_marks_them_terminal_v1() {
    let (db, _) = populated_202().await;
    let mut snapshot = Vec::new();
    for table in PRESERVED {
        let columns = columns(&db, table).await;
        assert!(!columns.iter().any(|column| column == "event_profile"));
        let rows = rows(&db, table, &columns).await;
        assert!(!rows.is_empty(), "{table} fixture is empty");
        snapshot.push((table, columns, rows));
    }
    assert_eq!(run_through_for_test(db.pool(), 203).await.unwrap(), 1);
    for (table, columns, before) in &snapshot {
        assert_eq!(&rows(&db, table, columns).await, before, "{table}");
    }
    for table in [
        "federation_subscriptions",
        "federation_remote_subscriptions",
    ] {
        let profiles: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT DISTINCT event_profile FROM {table}"
        )))
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(profiles, ["terminal_v1"], "{table}");
    }
}

/// The write was refused by a kind/outcome/generation pairing rule, not by an unrelated
/// foreign-key or uniqueness failure.
fn assert_pairing_rejection(error: &str, case: &str) {
    assert!(
        error.contains("CHECK constraint failed")
            || error.contains("does not match its occurrence kind"),
        "{case}: {error}"
    );
}

async fn rejects(db: &Database, sql: &str, message: &str) {
    let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(db.pool())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains(message), "{sql}: {error}");
}

/// The rebuilt tables pair kind with outcome, admit waits only on the wait profile, and
/// keep the predecessor's foreign keys and cascades.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn migrated_tables_pair_wait_kinds_with_profiles_and_keep_foreign_keys() {
    let (db, product) = populated_202().await;
    assert_eq!(run_through_for_test(db.pool(), 203).await.unwrap(), 1);
    rejects(
        &db,
        "INSERT INTO federation_terminal_identities(event_id,subscription_id,occurrence_kind,occurrence_id,generation,continuation_state) VALUES ('w','source-sub','question_request','q',0,'none')",
        "wait events require the terminal_and_waits_v2 profile",
    )
    .await;
    rejects(
        &db,
        "UPDATE federation_subscriptions SET event_profile = 'terminal_and_waits_v2'",
        "subscription event profile is immutable",
    )
    .await;
    rejects(
        &db,
        "UPDATE federation_remote_subscriptions SET event_profile = 'terminal_and_waits_v2' WHERE subscription_id = 'remote-sub'",
        "enrolled remote subscription event profile is immutable",
    )
    .await;
    sqlx::query("UPDATE federation_remote_subscriptions SET event_profile = 'terminal_and_waits_v2' WHERE subscription_id = 'pending-sub'")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO federation_enrollments
         (id, caller_instance_id, caller_display_name, credential_verifier, created_at_us)
         VALUES ('enrollment-2', 'peer-2', 'peer-2', ?2, 1);
         INSERT INTO federation_subscriptions(id,enrollment_id,product_id,created_at_us,event_profile)
         VALUES ('wait-sub','enrollment-2',?1,1,'terminal_and_waits_v2')",
    )
    .bind(&product)
    .bind("b".repeat(64))
    .execute(db.pool())
    .await
    .unwrap();
    for (kind, generation, state, ok) in [
        ("task_approval_wait", 0, "none", true),
        ("question_request", 1, "none", false),
        ("question_request", 0, "awaiting", false),
    ] {
        let result = sqlx::query("INSERT INTO federation_terminal_identities(event_id,subscription_id,occurrence_kind,occurrence_id,generation,continuation_state) VALUES (?1,'wait-sub',?2,'occ',?3,?4)")
            .bind(format!("{kind}-{generation}-{state}")).bind(kind).bind(generation).bind(state)
            .execute(db.pool()).await;
        match result {
            Ok(_) => assert!(ok, "{kind} {generation} {state} was admitted"),
            Err(error) => {
                assert!(!ok, "{kind} {generation} {state}: {error}");
                assert_pairing_rejection(&error.to_string(), kind);
            }
        }
    }
    let wait = "task_approval_wait-0-none";
    for (outcome, exhausted) in [
        ("completed", 0),
        ("awaiting_user_response", 0),
        ("awaiting_task_approval", 1),
    ] {
        let error = sqlx::query("INSERT INTO federation_terminal_payloads(event_id,source_transcript_id,outcome,context_exhausted,occurred_at_us,payload_bytes) VALUES (?1,'t',?2,?3,1,1)")
            .bind(wait).bind(outcome).bind(exhausted).execute(db.pool()).await.unwrap_err().to_string();
        assert_pairing_rejection(&error, outcome);
    }
    sqlx::query("INSERT INTO federation_terminal_payloads(event_id,source_transcript_id,outcome,context_exhausted,occurred_at_us,payload_bytes) VALUES (?1,'t','awaiting_task_approval',0,1,1)")
        .bind(wait).execute(db.pool()).await.unwrap();
    rejects(
        &db,
        "INSERT INTO federation_terminal_payloads(event_id,source_transcript_id,outcome,context_exhausted,occurred_at_us,payload_bytes) VALUES ('event-one','t','awaiting_task_approval',0,1,1)",
        "event payload outcome does not match its occurrence kind",
    )
    .await;
    rejects(
        &db,
        "INSERT INTO federation_terminal_payloads(event_id,source_transcript_id,outcome,context_exhausted,occurred_at_us,payload_bytes) VALUES ('missing','t','completed',0,1,1)",
        "event payload outcome does not match its occurrence kind",
    )
    .await;
    rejects(
        &db,
        "UPDATE federation_terminal_payloads SET outcome = 'failed' WHERE event_id = 'event-two'",
        "event payload outcome is immutable",
    )
    .await;
    rejects(
        &db,
        "UPDATE federation_terminal_identities SET occurrence_kind = 'question_request' WHERE event_id = 'event-two'",
        "subscription event identity is immutable",
    )
    .await;
    rejects(
        &db,
        "INSERT INTO federation_delivery_authorizations(authorization_id,subscription_id,after_cursor,through_cursor,kind,event_id) VALUES ('orphan','source-sub',2,3,'fact','missing')",
        "FOREIGN KEY",
    )
    .await;

    rejects(
        &db,
        "INSERT INTO federation_remote_admissions(admission_id,destination_instance_id,subscription_id,kind,after_cursor,through_cursor) VALUES ('federation:v1-wait','peer','remote-sub','fact',2,3);
         INSERT INTO federation_received_facts(admission_id,destination_instance_id,event_id,occurrence_kind,occurrence_id,occurrence_generation,source_transcript_id,outcome,occurred_at_us) VALUES ('federation:v1-wait','peer','remote-v1-wait','question_request','q',0,'t','awaiting_user_response',1)",
        "received wait events require the terminal_and_waits_v2 profile",
    )
    .await;
    sqlx::raw_sql(
        "INSERT INTO federation_remote_subscriptions(destination_instance_id,subscription_id,product_id,enrolled,event_profile) VALUES ('peer','wait-remote','wait-product',1,'terminal_and_waits_v2');
         INSERT INTO federation_remote_admissions(admission_id,destination_instance_id,subscription_id,kind,after_cursor,through_cursor) VALUES ('federation:wait','peer','wait-remote','fact',0,1),('federation:bad','peer','wait-remote','fact',1,2);
         INSERT INTO federation_received_facts(admission_id,destination_instance_id,event_id,occurrence_kind,occurrence_id,occurrence_generation,source_transcript_id,outcome,occurred_at_us) VALUES ('federation:wait','peer','remote-wait','question_request','q',0,'t','awaiting_user_response',1)",
    )
    .execute(db.pool())
    .await
    .unwrap();
    for (kind, generation, outcome) in [
        ("question_request", 0, "awaiting_task_approval"),
        ("task_approval_wait", 1, "awaiting_task_approval"),
        ("direct_turn", 0, "awaiting_user_response"),
    ] {
        let error = sqlx::query("INSERT INTO federation_received_facts(admission_id,destination_instance_id,event_id,occurrence_kind,occurrence_id,occurrence_generation,source_transcript_id,outcome,occurred_at_us) VALUES ('federation:bad','peer','remote-bad',?1,'x',?2,'t',?3,1)")
            .bind(kind).bind(generation).bind(outcome).execute(db.pool()).await.unwrap_err().to_string();
        assert_pairing_rejection(&error, &format!("{kind} {generation} {outcome}"));
    }

    sqlx::query("DELETE FROM federation_subscriptions WHERE id = 'source-sub'")
        .execute(db.pool())
        .await
        .unwrap();
    for table in [
        "federation_terminal_identities WHERE subscription_id = 'source-sub'",
        "federation_terminal_payloads WHERE event_id LIKE 'event-%'",
        "federation_delivery_authorizations",
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(count, 0, "{table}");
    }
}
