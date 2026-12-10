use super::super::{ReconcileStats, RetrievalError};
use super::*;
use crate::{Database, FileAttachment, MessageContent};
use phoenix_core::domain::db_schema::UserContent;
use std::sync::Arc;

async fn seed() -> Database {
    let db = Database::open_in_memory().await.unwrap();
    db.create_conversation("c-a", "a", "/tmp/a", true, None, None)
        .await
        .unwrap();
    db
}

async fn add(db: &Database, id: &str) {
    db.add_message(id, "c-a", &MessageContent::user(id), None, None)
        .await
        .unwrap();
}

async fn add_many(db: &Database, count: i64) {
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
         INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at)
         SELECT 'm' || i, 'c-a', i, 'system', '{\"text\":\"t' || i || '\"}', '2026-01-01T00:00:00Z' FROM n WHERE i <= ?1",
    )
    .bind(count)
    .execute(db.pool())
    .await
    .unwrap();
}

async fn unindex(db: &Database, id: &str) {
    for sql in [
        "DELETE FROM message_fts WHERE rowid IN
         (SELECT fts_rowid FROM message_fts_rows WHERE message_id = ?1)",
        "DELETE FROM message_fts_rows WHERE message_id = ?1",
    ] {
        sqlx::query(sql).bind(id).execute(db.pool()).await.unwrap();
    }
}

async fn pages(db: &Database) -> Vec<ComparedPage> {
    let retriever = db.fts_retriever();
    let mut cursor = retriever.start_comparison().await.unwrap();
    let mut pages = Vec::new();
    while let Some(page) = retriever.compare_page(&mut cursor).await.unwrap() {
        pages.push(page);
    }
    pages
}

async fn differing(db: &Database) -> Vec<String> {
    pages(db)
        .await
        .into_iter()
        .flat_map(|p| p.differing)
        .collect()
}

#[tokio::test]
async fn every_message_is_compared_once_and_a_page_holds_at_most_its_bound() {
    for count in [
        0,
        1,
        MESSAGE_PAGE - 1,
        MESSAGE_PAGE,
        MESSAGE_PAGE + 1,
        3 * MESSAGE_PAGE,
    ] {
        let db = seed().await;
        add_many(&db, count).await;
        let seen = pages(&db).await;
        assert!(seen
            .iter()
            .all(|page| i64::try_from(page.compared).unwrap() <= MESSAGE_PAGE));
        let mut ids: Vec<String> = seen.into_iter().flat_map(|page| page.differing).collect();
        let expected: HashSet<String> = (1..=count).map(|i| format!("m{i}")).collect();
        assert_eq!(ids.len(), expected.len(), "{count}: each message once");
        assert_eq!(ids.drain(..).collect::<HashSet<_>>(), expected);
    }
}

#[tokio::test]
async fn a_pass_over_pages_indexes_every_message_and_then_finds_no_difference() {
    let db = seed().await;
    let count = 2 * MESSAGE_PAGE + 1;
    add_many(&db, count).await;
    let stats = db.fts_retriever().reconcile().await.unwrap();
    assert_eq!(
        stats,
        ReconcileStats {
            indexed: usize::try_from(count).unwrap(),
            ..ReconcileStats::default()
        }
    );
    let seen = pages(&db).await;
    assert_eq!(seen.len(), 3);
    assert!(seen.iter().all(|page| page.differing.is_empty()));
}

#[tokio::test]
async fn pages_seek_to_their_start_instead_of_reading_what_came_before() {
    let db = seed().await;
    for (sql, seek) in [
        (
            MESSAGE_PAGE_SQL,
            "SEARCH messages USING INTEGER PRIMARY KEY (rowid>? AND rowid<?)",
        ),
        (
            LOCATOR_PAGE_SQL,
            "SEARCH message_fts_rows USING INTEGER PRIMARY KEY (rowid>?)",
        ),
        (
            SIZE_PAGE_SQL,
            "SEARCH messages USING INTEGER PRIMARY KEY (rowid>? AND rowid<?)",
        ),
        (
            INDEXED_SQL,
            "SEARCH r USING INDEX idx_message_fts_rows_message_id",
        ),
        (INDEXED_SQL, "SCAN f VIRTUAL TABLE INDEX 0:="),
        // FTS5 names its rowid bounds in the index string: `>` then `<`.
        (PHYSICAL_PAGE_SQL, "VIRTUAL TABLE INDEX 0:><"),
    ] {
        let plan: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert!(plan.iter().any(|row| row.3.contains(seek)), "{plan:?}");
    }
}

#[tokio::test]
async fn missing_changed_and_duplicated_rows_differ_and_matching_ones_do_not() {
    let db = seed().await;
    for id in ["same", "missing", "changed", "doubled"] {
        add(&db, id).await;
    }
    unindex(&db, "missing").await;
    sqlx::query(
        "UPDATE messages SET content = '{\"text\":\"later\"}' WHERE message_id = 'changed'",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let rowid = sqlx::query("INSERT INTO message_fts (text) VALUES ('doubled')")
        .execute(db.pool())
        .await
        .unwrap()
        .last_insert_rowid();
    sqlx::query(
        "INSERT INTO message_fts_rows
         SELECT ?1, message_id, chunk_ordinal, conversation_id, message_type, created_at, content_hash
         FROM message_fts_rows WHERE message_id = 'doubled'",
    )
    .bind(rowid)
    .execute(db.pool())
    .await
    .unwrap();

    assert_eq!(differing(&db).await, ["missing", "changed", "doubled"]);
    let stats = db.fts_retriever().reconcile().await.unwrap();
    assert_eq!((stats.indexed, stats.reindexed, stats.pruned), (1, 2, 0));
    assert!(differing(&db).await.is_empty());
}

#[tokio::test]
async fn a_row_whose_text_is_gone_differs() {
    let db = seed().await;
    add(&db, "hollow").await;
    sqlx::query(
        "DELETE FROM message_fts WHERE rowid =
         (SELECT fts_rowid FROM message_fts_rows WHERE message_id = 'hollow')",
    )
    .execute(db.pool())
    .await
    .unwrap();
    assert_eq!(differing(&db).await, ["hollow"]);
    assert_eq!(db.fts_retriever().reconcile().await.unwrap().indexed, 1);
    assert!(differing(&db).await.is_empty());
}

#[tokio::test]
async fn only_the_json_boolean_hides_a_message_from_the_comparison() {
    let hidden = serde_json::json!({ "hidden": true });
    for (display, hides) in [
        (hidden.to_string(), true),
        ("{\"hidd\\u0065n\":true}".to_string(), true),
        ("{\"hidden\":1}".to_string(), false),
        ("{\"hidden\":\"true\"}".to_string(), false),
        ("{\"hidden\":true".to_string(), false),
        ("{\"other\":true}".to_string(), false),
    ] {
        let db = seed().await;
        add(&db, "m").await;
        sqlx::query("UPDATE messages SET display_data = ?1")
            .bind(&display)
            .execute(db.pool())
            .await
            .unwrap();
        let expected: &[&str] = if hides { &["m"] } else { &[] };
        assert_eq!(differing(&db).await, expected, "{display}");
    }
}

#[tokio::test]
async fn attached_files_are_part_of_the_compared_text() {
    let db = seed().await;
    let content = MessageContent::User(UserContent {
        text: "see file".into(),
        images: Vec::new(),
        files: vec![FileAttachment {
            original_name: "report.csv".into(),
            media_type: "text/csv".into(),
            size_bytes: 3,
            stored_path: "/tmp/report.csv".into(),
        }],
        llm_text: None,
        is_meta: false,
    });
    db.add_message("m", "c-a", &content, None, None)
        .await
        .unwrap();
    assert!(differing(&db).await.is_empty());
    sqlx::query("DELETE FROM message_files")
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(differing(&db).await, ["m"]);
}

#[tokio::test]
async fn a_row_written_after_the_pass_began_does_not_extend_it() {
    let db = seed().await;
    add_many(&db, MESSAGE_PAGE).await;
    let retriever = db.fts_retriever();
    let mut cursor = retriever.start_comparison().await.unwrap();
    let first = retriever.compare_page(&mut cursor).await.unwrap().unwrap();
    assert_eq!(i64::try_from(first.compared).unwrap(), MESSAGE_PAGE);
    add(&db, "late").await;
    assert_eq!(retriever.compare_page(&mut cursor).await.unwrap(), None);
}

#[tokio::test]
async fn deleting_the_cursor_row_skips_nothing() {
    let db = seed().await;
    add_many(&db, MESSAGE_PAGE + 2).await;
    let retriever = db.fts_retriever();
    let mut cursor = retriever.start_comparison().await.unwrap();
    retriever.compare_page(&mut cursor).await.unwrap().unwrap();
    sqlx::query("DELETE FROM messages WHERE message_id = ?1")
        .bind(format!("m{MESSAGE_PAGE}"))
        .execute(db.pool())
        .await
        .unwrap();
    let rest = retriever.compare_page(&mut cursor).await.unwrap().unwrap();
    assert_eq!(rest.compared, 2);
}

#[tokio::test]
async fn locator_check_sees_one_sided_rows_anywhere_and_accepts_matching_sets() {
    let full = LOCATOR_PAGE;
    for count in [0, 1, full - 1, full, full + 1] {
        let db = seed().await;
        for sql in [
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO message_fts (rowid, text) SELECT i, 't' FROM n WHERE i <= ?1",
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO message_fts_rows SELECT i, 'm', 0, 'c-a', 'user', '', '' FROM n WHERE i <= ?1",
        ] {
            sqlx::query(sql).bind(count).execute(db.pool()).await.unwrap();
        }
        let retriever = db.fts_retriever();
        assert!(
            !retriever
                .locator_repair_required(&mut || Ok(()))
                .await
                .unwrap(),
            "{count}"
        );
        for (table, column, rowid) in [
            ("message_fts", "rowid", 1),
            ("message_fts", "rowid", count),
            ("message_fts_rows", "fts_rowid", 1),
            ("message_fts_rows", "fts_rowid", count),
        ] {
            if count == 0 {
                continue;
            }
            let mut connection = db.pool().acquire().await.unwrap();
            let sql = format!("DELETE FROM {table} WHERE {column} = {rowid}");
            sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
                .execute(&mut *connection)
                .await
                .unwrap();
            drop(connection);
            assert!(
                retriever
                    .locator_repair_required(&mut || Ok(()))
                    .await
                    .unwrap(),
                "{count}: {sql}"
            );
            let restore = if table == "message_fts" {
                format!("INSERT INTO message_fts (rowid, text) VALUES ({rowid}, 't')")
            } else {
                format!(
                    "INSERT INTO message_fts_rows VALUES ({rowid}, 'm', 0, 'c-a', 'user', '', '')"
                )
            };
            sqlx::query(sqlx::AssertSqlSafe(restore))
                .execute(db.pool())
                .await
                .unwrap();
            assert!(!retriever
                .locator_repair_required(&mut || Ok(()))
                .await
                .unwrap());
        }
        // A row past the last locator, and one before the first.
        for rowid in [count + 10, -5] {
            sqlx::query("INSERT INTO message_fts (rowid, text) VALUES (?1, 't')")
                .bind(rowid)
                .execute(db.pool())
                .await
                .unwrap();
            assert!(
                retriever
                    .locator_repair_required(&mut || Ok(()))
                    .await
                    .unwrap(),
                "{count} {rowid}"
            );
            sqlx::query("DELETE FROM message_fts WHERE rowid = ?1")
                .bind(rowid)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn a_denied_page_stops_the_pass_before_it_reads_the_next() {
    let db = seed().await;
    add_many(&db, 3 * MESSAGE_PAGE).await;
    db.fts_retriever().reconcile().await.unwrap();
    let retriever = Arc::new(db.fts_retriever());
    let mut admitted = 0;
    let result = retriever
        .reconcile_with_admission(move || {
            admitted += 1;
            // One page of locators, one page of messages, then closed.
            if admitted > 2 {
                return Err(RetrievalError::Db(sqlx::Error::Protocol("closed".into())));
            }
            Ok(())
        })
        .unwrap()
        .await;
    assert!(result.is_err());
    let crate::retrieval::ReconciliationStatus::Failed { progress, .. } =
        retriever.reconciliation_status()
    else {
        panic!("a denied pass must not be ready");
    };
    assert_eq!(
        progress.phase,
        crate::retrieval::ReconciliationPhase::Messages
    );
    assert_eq!(
        i64::try_from(progress.processed_messages).unwrap(),
        MESSAGE_PAGE
    );
}

#[tokio::test]
async fn pages_writes_and_pruning_are_each_admitted_without_overlap() {
    let db = seed().await;
    add_many(&db, 3).await;
    let held = Arc::new(());
    let taken = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (permit, log) = (Arc::clone(&held), Arc::clone(&taken));
    let retriever = Arc::new(db.fts_retriever());
    let stats = retriever
        .reconcile_with_admission(move || {
            log.lock().unwrap().push(Arc::strong_count(&permit));
            Ok(Arc::clone(&permit))
        })
        .unwrap()
        .await
        .unwrap();
    assert_eq!(stats.indexed, 3);
    // One page, three writes, one prune; none overlaps another.
    assert_eq!(*taken.lock().unwrap(), [2; 5]);
}

#[tokio::test]
async fn equal_counts_of_different_rows_need_a_repair() {
    let db = seed().await;
    add(&db, "m").await;
    let retriever = db.fts_retriever();
    assert!(!retriever
        .locator_repair_required(&mut || Ok(()))
        .await
        .unwrap());
    sqlx::query("UPDATE message_fts_rows SET fts_rowid = fts_rowid + 1")
        .execute(db.pool())
        .await
        .unwrap();
    assert!(retriever
        .locator_repair_required(&mut || Ok(()))
        .await
        .unwrap());
}

#[tokio::test]
async fn a_denied_locator_repair_changes_nothing() {
    let db = seed().await;
    add(&db, "m").await;
    sqlx::query("DELETE FROM message_fts")
        .execute(db.pool())
        .await
        .unwrap();
    let retriever = Arc::new(db.fts_retriever());
    let mut admitted = 0;
    let result = retriever
        .reconcile_with_admission(move || {
            admitted += 1;
            if admitted > 1 {
                return Err(RetrievalError::Db(sqlx::Error::Protocol("closed".into())));
            }
            Ok(())
        })
        .unwrap()
        .await;
    assert!(result.is_err());
    let crate::retrieval::ReconciliationStatus::Failed { progress, .. } =
        retriever.reconciliation_status()
    else {
        panic!("a denied pass must not be ready");
    };
    assert_eq!(
        progress.phase,
        crate::retrieval::ReconciliationPhase::LocatorRepair
    );
    let locators: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM message_fts_rows")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(locators, 1);
}

#[tokio::test]
async fn a_denied_locator_page_stops_the_check_before_the_next() {
    let db = seed().await;
    add_many(&db, LOCATOR_PAGE + 1).await;
    db.fts_retriever().reconcile().await.unwrap();
    let retriever = db.fts_retriever();
    let mut admitted = 0;
    let result = retriever
        .locator_repair_required(&mut || {
            admitted += 1;
            if admitted > 1 {
                return Err(RetrievalError::Db(sqlx::Error::Protocol("closed".into())));
            }
            Ok(())
        })
        .await;
    assert!(result.is_err());
    assert_eq!(admitted, 2);
}

#[tokio::test]
async fn a_page_stops_at_its_bytes_and_always_holds_one_message() {
    let half = PAGE_BYTES / 2;
    // Sizes in half pages, then the messages each page is expected to hold.
    let cases: [(&[i64], &[usize]); 6] = [
        (&[0, 0, 0], &[3]),
        (&[1, 1, 1], &[1, 1, 1]),
        (&[3, 0, 0], &[1, 2]),
        (&[0, 3, 0], &[1, 1, 1]),
        (&[0, 0, 3], &[2, 1]),
        (&[3, 3], &[1, 1]),
    ];
    for (sizes, expected) in cases {
        let db = seed().await;
        add_many(&db, i64::try_from(sizes.len()).unwrap()).await;
        for (i, size) in (1..).zip(sizes) {
            // Display data counts too: odd messages carry their size there.
            let sql = if i % 2 == 1 {
                "UPDATE messages SET display_data = '{}' || printf('%*s', ?1, '')
                 WHERE message_id = 'm' || ?2"
            } else {
                "UPDATE messages SET content = content || printf('%*s', ?1, '')
                 WHERE message_id = 'm' || ?2"
            };
            sqlx::query(sql)
                .bind(size * half)
                .bind(i)
                .execute(db.pool())
                .await
                .unwrap();
        }
        let seen: Vec<usize> = pages(&db).await.iter().map(|page| page.compared).collect();
        assert_eq!(seen, expected, "{sizes:?}");
    }
}

#[test]
fn bytes_are_counted_up_to_the_bound_and_no_further() {
    let row = |size| (0, String::new(), String::new(), size);
    for (sizes, expected) in [
        (vec![], 0),
        (vec![row(PAGE_BYTES)], 1),
        (vec![row(PAGE_BYTES), row(1)], 1),
        (vec![row(PAGE_BYTES - 1), row(1)], 2),
        (vec![row(PAGE_BYTES - 1), row(2), row(0)], 1),
        (vec![row(PAGE_BYTES + 1), row(1)], 1),
    ] {
        assert_eq!(bounded(&sizes).len(), expected, "{sizes:?}");
    }
}

#[tokio::test]
async fn a_page_is_decoded_and_compared_off_the_async_worker() {
    let db = seed().await;
    add(&db, "m").await;
    let seen = pages(&db).await;
    assert_eq!(seen.len(), 1);
    assert_ne!(seen[0].thread, std::thread::current().id());
}

#[tokio::test]
async fn a_write_between_a_pages_reads_is_outside_its_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("page-snapshot.db");
    let db = Database::open_migrated_for_test(path.to_str().unwrap())
        .await
        .unwrap();
    db.create_conversation("c-a", "a", "/tmp/a", true, None, None)
        .await
        .unwrap();
    for id in ["edited", "removed"] {
        add(&db, id).await;
    }
    let writer = Database::open(path.to_str().unwrap()).await.unwrap();
    let mut retriever = db.fts_retriever();
    let barrier = Arc::new(crate::retrieval::SourceSnapshotTestBarrier::default());
    retriever.install_source_snapshot_test_barrier(barrier.clone());
    let page = tokio::spawn(async move {
        let mut cursor = retriever.start_comparison().await.unwrap();
        retriever.compare_page(&mut cursor).await
    });
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(10),
        barrier.hydrated.notified(),
    )
    .await
    .expect("the page reads its messages");

    writer
        .update_message_display_data("edited", &serde_json::json!({ "hidden": true }))
        .await
        .unwrap();
    unindex(&writer, "removed").await;
    barrier.release.notify_one();

    let page = page.await.unwrap().unwrap().unwrap();
    assert_eq!(page.compared, 2);
    assert!(page.differing.is_empty(), "{:?}", page.differing);
    // Control: a page read after the write sees it.
    assert_eq!(differing(&db).await, ["removed"]);
}
