use phoenix_core::domain::db_schema::{InputOrigin, MessageContent};
use phoenix_core::domain::sm_state::{ContinuationSummaryRequest, ConvState};

use super::run_through_for_test;
use crate::{Database, RerunnableCloseFinish};

const MIGRATION: &str = include_str!("drop_close_attempts.sql");

const PHASES: [&str; 5] = [
    "awaiting_blocker_resolution",
    "settling_active_work",
    "awaiting_loss_confirmation",
    "retirement_requested",
    "needs_repair",
];

/// A database at 195 holding one conversation `root` and an unfinished, sealed
/// attempt that captured it as member, participant and scope.
async fn with_attempt(phase: &str) -> Database {
    let db = Database::open_in_memory_prefix_for_test(195).await.unwrap();
    let root = db
        .create_conversation("root", "root", "/tmp", true, None, Some("gpt-5.6-sol"))
        .await
        .unwrap();
    let guards: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_schema WHERE type = 'trigger' AND tbl_name IN (
             'close_obligations', 'close_attempt_members', 'close_attempt_scopes',
             'close_attempt_participants')",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    let mut saved = Vec::new();
    for guard in guards {
        let sql: String = sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE name = ?1")
            .bind(&guard)
            .fetch_one(db.pool())
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP TRIGGER {guard}")))
            .execute(db.pool())
            .await
            .unwrap();
        saved.push(sql);
    }
    let inspected = matches!(
        phase,
        "awaiting_loss_confirmation" | "retirement_requested" | "needs_repair"
    );
    sqlx::query(
        "INSERT INTO close_obligations (attempt_id, product_conversation_id, phase, created_at,
             updated_at, topology_sealed, inspection_generation, inspection_fingerprint)
         VALUES ('attempt', ?1, ?2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 1, ?3, ?3)",
    )
    .bind(root.product_conversation_id.as_str())
    .bind(phase)
    .bind(inspected.then_some("1"))
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO close_attempt_members (attempt_id, conversation_id, member_role,
             continuation_ordinal, captured_state_kind, captured_runtime_role, captured_at)
         VALUES ('attempt', 'root', 'root_latest', 0, 'idle', 'user', '2026-01-01T00:00:00Z')",
    )
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO close_attempt_scopes (attempt_id, scope, captured_at)
         SELECT 'attempt', work_scope_id, '2026-01-01T00:00:00Z'
         FROM conversations WHERE id = 'root' AND work_scope_id IS NOT NULL",
    )
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO close_attempt_participants
             (attempt_id, product_conversation_id, conversation_id, captured_at_unix_micros)
         VALUES ('attempt', ?1, 'root', 0)",
    )
    .bind(root.product_conversation_id.as_str())
    .execute(db.pool())
    .await
    .unwrap();
    for sql in saved {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(db.pool())
            .await
            .unwrap();
    }
    db
}

async fn migrated(phase: &str) -> Database {
    let db = with_attempt(phase).await;
    assert_eq!(run_through_for_test(db.pool(), 196).await.unwrap(), 1);
    db
}

/// Establishes that the fixture is the state that aborted archival at 195.
#[tokio::test]
async fn unfinished_attempt_aborts_archival_before_196() {
    let db = with_attempt("awaiting_blocker_resolution").await;
    let error = sqlx::query("UPDATE conversations SET archived = 1 WHERE id = 'root'")
        .execute(db.pool())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("active Close preserves"));
}

#[tokio::test]
async fn no_schema_object_mentions_the_dropped_tables() {
    let names = |keyword: &str| -> Vec<&'static str> {
        MIGRATION
            .lines()
            .filter_map(|line| line.strip_prefix(keyword))
            .map(|rest| rest.trim_matches([' ', ';']))
            .map(|rest| rest.split_whitespace().next().unwrap())
            .collect()
    };
    let recreated = names("CREATE TRIGGER ");
    let gone_triggers: Vec<_> = names("DROP TRIGGER ")
        .into_iter()
        .filter(|name| !recreated.contains(name))
        .collect();
    let gone_relations = [names("DROP TABLE "), names("DROP VIEW ")].concat();
    assert_eq!((gone_triggers.len(), gone_relations.len()), (197, 40));
    for phase in PHASES {
        let db = migrated(phase).await;
        let schema: Vec<(String, String)> =
            sqlx::query_as("SELECT name, sql FROM sqlite_schema WHERE sql IS NOT NULL")
                .fetch_all(db.pool())
                .await
                .unwrap();
        let left: Vec<String> = schema
            .into_iter()
            .filter(|(name, sql)| {
                gone_triggers.contains(&name.as_str())
                    || gone_relations.contains(&name.as_str())
                    || sql
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .any(|word| gone_relations.contains(&word))
            })
            .map(|(name, _)| name)
            .collect();
        assert_eq!(left, Vec::<String>::new());
        assert!(sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(db.pool())
            .await
            .unwrap()
            .is_empty());
        assert_eq!(run_through_for_test(db.pool(), 196).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn close_finishes_over_an_unfinished_attempt() {
    for phase in PHASES {
        let db = migrated(phase).await;
        run_through_for_test(db.pool(), u32::MAX).await.unwrap();
        let product = db
            .get_conversation("root")
            .await
            .unwrap()
            .product_conversation_id;
        assert!(matches!(
            db.finish_rerunnable_close(&product, "root", "Closed.")
                .await
                .unwrap(),
            RerunnableCloseFinish::Closed { .. }
        ));
        assert!(db.get_conversation("root").await.unwrap().archived);
    }
}

#[tokio::test]
async fn deletion_succeeds_over_an_unfinished_attempt() {
    for phase in PHASES {
        let db = migrated(phase).await;
        assert!(db
            .delete_conversation_with_aggregate_result("root")
            .await
            .established()
            .expect("deletion classified")
            .unwrap());
    }
}

#[tokio::test]
async fn continuation_succeeds_over_a_sealed_attempt_with_a_captured_scope() {
    for phase in PHASES {
        let db = migrated(phase).await;
        // Continuation is current code; it needs the current schema.
        run_through_for_test(db.pool(), u32::MAX).await.unwrap();
        db.update_conversation_state(
            "root",
            &ConvState::AwaitingContinuation {
                request: ContinuationSummaryRequest {
                    operation_id: "operation".into(),
                    rejected_tool_calls: Vec::new(),
                    attempt: 1,
                },
            },
        )
        .await
        .unwrap();
        let content = MessageContent::continuation("summary");
        let summary = crate::Message {
            message_id: "summary".into(),
            conversation_id: "root".into(),
            sequence_id: 1,
            message_type: content.message_type(),
            content,
            display_data: None,
            usage_data: None,
            created_at: phoenix_time::utc_now(),
            origin: InputOrigin::SystemGenerated,
        };
        assert_eq!(
            db.commit_continuation(
                "root",
                "operation",
                &summary,
                &ConvState::ContextExhausted {
                    summary: "summary".into(),
                },
                summary.created_at,
            )
            .await
            .unwrap(),
            crate::ContinuationCommitOutcome::Applied
        );
        let outcome = db.continue_conversation("root").await.unwrap();
        assert!(matches!(outcome, crate::ContinueOutcome::Created(_)));
    }
}

#[tokio::test]
async fn sub_agent_batch_is_admitted_unless_the_product_is_history() {
    let insert = "INSERT INTO sub_agent_batches (batch_id, parent_conversation_id,
             parallel_work_qualified, admitted_at_unix_micros) VALUES ('batch', 'root', 0, 0)";
    for phase in PHASES {
        let db = migrated(phase).await;
        sqlx::query(insert).execute(db.pool()).await.unwrap();
    }
    let db = migrated("needs_repair").await;
    sqlx::query("UPDATE product_conversations SET ordinary_lifecycle = 'history'")
        .execute(db.pool())
        .await
        .unwrap();
    let error = sqlx::query(insert).execute(db.pool()).await.unwrap_err();
    assert!(error.to_string().contains("not open for admission"));
}

/// Each recreated trigger differs from its predecessor only by its Close clause.
#[tokio::test]
async fn recreated_triggers_lose_only_their_close_clause() {
    async fn sql(db: &Database, name: &str) -> String {
        let sql: String = sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE name = ?1")
            .bind(name)
            .fetch_one(db.pool())
            .await
            .unwrap();
        sql.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    let before = Database::open_in_memory_prefix_for_test(195).await.unwrap();
    let after = migrated("needs_repair").await;
    for name in [
        "conversation_goal_control_binding_admission",
        "conversation_goal_control_request_source",
        "federation_accept_steering",
        "federation_accept_turn",
        "watch_event_accept_steering",
        "watch_event_accept_turn",
    ] {
        let mut expected = sql(&before, name).await;
        for clause in [
            " AND NOT EXISTS (SELECT 1 FROM close_obligations o WHERE o.product_conversation_id = p.id AND o.phase <> 'completed')",
            " AND NOT EXISTS (SELECT 1 FROM close_obligations o WHERE o.product_conversation_id = p.id AND o.phase != 'completed')",
            " AND NOT EXISTS ( SELECT 1 FROM close_obligations o WHERE o.product_conversation_id = p.id AND o.phase != 'completed' )",
        ] {
            expected = expected.replace(clause, "");
        }
        assert_ne!(expected, sql(&before, name).await, "{name}");
        assert_eq!(sql(&after, name).await, expected, "{name}");
    }
}
