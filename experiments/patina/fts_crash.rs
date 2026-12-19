use crate::migrations;
use crate::retrieval::{Fts5Retriever, MessageRetriever, RetrievalRequest, RetrievalScope};
use crate::Database;
use phoenix_core::domain::db_schema::{InputOrigin, Message, MessageContent, MessageType};
use phoenix_core::domain::sm_event::SteerEntry;
use phoenix_core::domain::sm_state::ConvState;
use std::collections::HashSet;
use std::io::Write as _;

fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

fn boot_num() -> u32 {
    std::env::var("PATINA_BOOT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
}

fn db_path() -> String {
    std::env::var("PHOENIX_PATINA_DB").unwrap_or_else(|_| "/work/phoenix.db".to_string())
}

async fn assert_fts_exact_convergence(db: &Database) {
    // 1. Physical + FK integrity on a fresh connection
    {
        use sqlx::Connection as _;
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&db.path)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(5));
        let mut fresh = sqlx::SqliteConnection::connect_with(&opts)
            .await
            .expect("fresh integrity connection");
        let integrity: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_all(&mut fresh)
            .await
            .expect("PRAGMA integrity_check");
        assert_eq!(
            integrity,
            vec!["ok".to_string()],
            "integrity_check failed: {integrity:?}"
        );
        let fks = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&mut fresh)
            .await
            .expect("PRAGMA foreign_key_check");
        assert!(
            fks.is_empty(),
            "foreign_key_check failed: {} rows",
            fks.len()
        );
        let _ = fresh.close().await;
    }

    // 2. Exact 1:1 locator consistency between message_fts and message_fts_rows
    let orphan_locators: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_fts_rows WHERE fts_rowid NOT IN (SELECT rowid FROM message_fts)",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(
        orphan_locators, 0,
        "message_fts_rows has dangling fts_rowid"
    );

    let orphan_fts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_fts WHERE rowid NOT IN (SELECT fts_rowid FROM message_fts_rows)",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(orphan_fts, 0, "message_fts has unreferenced rowid");

    // 3. Exact set equality between indexable messages and message_fts_rows
    // Hidden messages intentionally keep an empty-text tombstone row in message_fts_rows
    // (content_fingerprint("")) so reconcile() knows they are up to date without resurfacing them.
    let source_rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT message_id, display_data FROM messages WHERE message_type IN ('user', 'agent', 'tool')",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    let mut source_ids = HashSet::new();
    let mut hidden_ids = HashSet::new();
    for (mid, dd) in source_rows {
        let is_hidden = dd
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .and_then(|v| v.get("hidden").and_then(serde_json::Value::as_bool))
            .unwrap_or(false);
        if is_hidden {
            hidden_ids.insert(mid.clone());
        }
        source_ids.insert(mid);
    }

    let indexed_ids: HashSet<String> =
        sqlx::query_scalar("SELECT DISTINCT message_id FROM message_fts_rows")
            .fetch_all(db.pool())
            .await
            .unwrap()
            .into_iter()
            .collect();

    let missing: Vec<_> = source_ids.difference(&indexed_ids).cloned().collect();
    let extra: Vec<_> = indexed_ids.difference(&source_ids).cloned().collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "FTS drift after reconcile! missing={missing:?} extra(orphans)={extra:?}"
    );

    // Every hidden message's FTS row MUST have empty text (never resurface stale text)
    for hid in &hidden_ids {
        let texts: Vec<String> = sqlx::query_scalar(
            "SELECT f.text FROM message_fts f JOIN message_fts_rows r ON r.fts_rowid = f.rowid WHERE r.message_id = ?1",
        )
        .bind(hid)
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert!(
            texts.iter().all(|t| t.is_empty()),
            "HIDDEN message {hid} still has non-empty FTS text after reconcile: {texts:?}"
        );
    }

    // 4. Live searchability check for every surviving user message containing a unique sentinel token
    let retriever = Fts5Retriever::new(db.pool().clone(), db.sqlite_workload_collector.clone());
    let user_rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT message_id, content, display_data FROM messages WHERE message_type = 'user'",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    for (mid, content_json, dd) in user_rows {
        let is_hidden = dd
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .and_then(|v| v.get("hidden").and_then(serde_json::Value::as_bool))
            .unwrap_or(false);
        if let Some(tok) = content_json
            .split('"')
            .find(|part| part.starts_with("sentinel"))
        {
            let hits = retriever
                .retrieve(RetrievalRequest::natural_language(
                    tok,
                    RetrievalScope::Global,
                    20,
                ))
                .await
                .unwrap_or_else(|e| panic!("retrieve({tok}) failed: {e}"));
            if is_hidden {
                assert!(
                    !hits.iter().any(|h| h.message_id == mid),
                    "HIDDEN message {mid} with token {tok} resurfaced in FTS5 search: {hits:?}"
                );
            } else {
                assert!(
                    hits.iter().any(|h| h.message_id == mid),
                    "message {mid} with token {tok} missing from FTS5 search results: {hits:?}"
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn fts_immediate_searchability_without_restart() {
    let path = db_path();
    let db = Database::open(&path).await.expect("open db");
    migrations::run_pending_migrations(db.pool())
        .await
        .expect("migrate");
    db.create_conversation("c1", "c1", "/tmp", true, None, Some("gpt-6.2-sol"))
        .await
        .unwrap();

    // 1. Ordinary add_message_with_seq must be immediately searchable
    db.add_message_with_seq(
        "m-ordinary",
        "c1",
        1,
        &MessageContent::user("sentinelordinaryalpha"),
        None,
        None,
    )
    .await
    .unwrap();

    // 2. Drained steering message MUST also be immediately searchable without restart (REQ-RET-003)
    let steer = SteerEntry {
        origin: InputOrigin::UnknownHistorical,
        text: "sentinelsteeredbeta".into(),
        llm_text: None,
        images: vec![],
        files: vec![],
        message_id: "m-steered".into(),
        user_agent: None,
        skill_invocation: None,
    };
    db.append_steering_entry("c1", &steer, "fp-steer-1")
        .await
        .unwrap();
    let drained = Message {
        message_id: "m-steered".into(),
        origin: InputOrigin::UnknownHistorical,
        conversation_id: "c1".into(),
        sequence_id: 2,
        message_type: MessageType::User,
        content: MessageContent::user("sentinelsteeredbeta"),
        display_data: None,
        usage_data: None,
        created_at: phoenix_time::utc_now(),
    };
    db.commit_steering_drain("c1", &[drained], &ConvState::Idle, phoenix_time::utc_now())
        .await
        .unwrap();

    // Assert BOTH are retrievable immediately (no reconcile() called!)
    assert_fts_exact_convergence(&db).await;
    db.pool().close().await;
    emit("FTS_IMMEDIATE_OK");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn fts_crash_reconcile_convergence() {
    let boot = boot_num();
    let path = db_path();

    if boot >= 2 {
        let db = Database::open(&path)
            .await
            .unwrap_or_else(|e| panic!("boot {boot}: open failed: {e}"));
        migrations::run_pending_migrations(db.pool())
            .await
            .unwrap_or_else(|e| panic!("boot {boot}: migrate failed: {e}"));
        let retriever = Fts5Retriever::new(db.pool().clone(), db.sqlite_workload_collector.clone());
        retriever
            .reconcile()
            .await
            .unwrap_or_else(|e| panic!("boot {boot}: reconcile failed: {e}"));
        assert_fts_exact_convergence(&db).await;
        // Deleted conversation c2's token must NOT appear if c2 is gone
        let c2_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversations WHERE id = 'c2')")
                .fetch_one(db.pool())
                .await
                .unwrap();
        if !c2_exists {
            let hits = retriever
                .retrieve(RetrievalRequest::natural_language(
                    "sentineldeletedgamma",
                    RetrievalScope::Global,
                    10,
                ))
                .await
                .unwrap();
            assert!(
                hits.is_empty(),
                "deleted conversation c2 resurfaced in FTS5 after crash+reconcile: {hits:?}"
            );
        }
        db.pool().close().await;
        emit(&format!("FTS_RECOVERY_OK {boot}"));
        return;
    }

    let db1 = Database::open(&path).await.expect("open db1");
    migrations::run_pending_migrations(db1.pool())
        .await
        .expect("migrate db1");
    let db2 = Database::open(&path).await.expect("open db2");

    db1.create_conversation("c1", "c1", "/tmp", true, None, Some("gpt-6.2-sol"))
        .await
        .unwrap();
    db1.create_conversation("c2", "c2", "/tmp", true, None, Some("gpt-6.2-sol"))
        .await
        .unwrap();

    db1.add_message_with_seq(
        "m1",
        "c1",
        1,
        &MessageContent::user("sentinelalphaone"),
        None,
        None,
    )
    .await
    .unwrap();
    db1.add_message_with_seq(
        "m2",
        "c2",
        1,
        &MessageContent::user("sentineldeletedgamma"),
        None,
        None,
    )
    .await
    .unwrap();

    let steer = SteerEntry {
        origin: InputOrigin::UnknownHistorical,
        text: "sentinelsteeredbeta".into(),
        llm_text: None,
        images: vec![],
        files: vec![],
        message_id: "s1".into(),
        user_agent: None,
        skill_invocation: None,
    };
    db1.append_steering_entry("c1", &steer, "fp-s1")
        .await
        .unwrap();
    let drained = Message {
        message_id: "s1".into(),
        origin: InputOrigin::UnknownHistorical,
        conversation_id: "c1".into(),
        sequence_id: 2,
        message_type: MessageType::User,
        content: MessageContent::user("sentinelsteeredbeta"),
        display_data: None,
        usage_data: None,
        created_at: phoenix_time::utc_now(),
    };
    db1.commit_steering_drain("c1", &[drained], &ConvState::Idle, phoenix_time::utc_now())
        .await
        .unwrap();

    // Race concurrent reconcile on db2 against hide + delete_conversation(c2) + add_message(c1) on db1
    let retriever = Fts5Retriever::new(db2.pool().clone(), db2.sqlite_workload_collector.clone());
    let (r_rec, r_mut) = tokio::join!(retriever.reconcile(), async {
        db1.update_message_display_data("m1", &serde_json::json!({"hidden": true}))
            .await?;
        db1.delete_conversation("c2").await?;
        db1.add_message_with_seq(
            "m3",
            "c1",
            3,
            &MessageContent::user("sentinelpostdelete"),
            None,
            None,
        )
        .await?;
        Ok::<_, crate::DbError>(())
    });
    r_rec.expect("concurrent reconcile must not fail");
    r_mut.expect("concurrent delete + add_message must not fail");

    // Final reconcile + exact convergence
    let retriever2 = Fts5Retriever::new(db1.pool().clone(), db1.sqlite_workload_collector.clone());
    retriever2.reconcile().await.unwrap();
    assert_fts_exact_convergence(&db1).await;

    db2.pool().close().await;
    db1.pool().close().await;
    emit("FTS_BOOT1_DONE");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn fts_disk_fault_workload() {
    let ops = std::env::args()
        .find_map(|a| a.strip_prefix("--skip=ops:").map(ToOwned::to_owned))
        .unwrap_or_else(|| "CMDSRLXDMR".to_string());
    let path = db_path();
    let Ok(db1) = Database::open(&path).await else {
        return;
    };
    if migrations::run_pending_migrations(db1.pool())
        .await
        .is_err()
    {
        return;
    }
    let db2 = Database::open(&path).await.ok();

    let mut convs: Vec<(String, i64)> = Vec::new();
    let mut msg_ids: Vec<(String, String)> = Vec::new();
    let mut c_idx = 0usize;
    let mut m_idx = 0usize;

    for ch in ops.chars() {
        match ch {
            'C' => {
                c_idx += 1;
                let cid = format!("fc-{c_idx}");
                if db1
                    .create_conversation(&cid, &cid, "/tmp", true, None, Some("gpt-6.2-sol"))
                    .await
                    .is_ok()
                {
                    convs.push((cid, 1));
                }
            }
            'M' if !convs.is_empty() => {
                m_idx += 1;
                let slot = m_idx % convs.len();
                let (cid, seq) = &mut convs[slot];
                let mid = format!("fm-{m_idx}");
                let tok = format!("sentinelmsg{m_idx}");
                if db1
                    .add_message_with_seq(&mid, cid, *seq, &MessageContent::user(&tok), None, None)
                    .await
                    .is_ok()
                {
                    msg_ids.push((cid.clone(), mid));
                    *seq += 1;
                }
            }
            'H' if !msg_ids.is_empty() => {
                let (_, mid) = &msg_ids[0];
                let _ = db1
                    .update_message_display_data(mid, &serde_json::json!({"hidden": true}))
                    .await;
            }
            'U' if !msg_ids.is_empty() => {
                let (_, mid) = &msg_ids[0];
                let _ = db1
                    .update_message_display_data(mid, &serde_json::json!({"hidden": false}))
                    .await;
            }
            'D' => {
                // Inject simulated locator corruption: drop one message_fts_rows row without touching message_fts
                let _ = sqlx::query(
                    "DELETE FROM message_fts_rows WHERE fts_rowid IN (SELECT fts_rowid FROM message_fts_rows LIMIT 1)",
                )
                .execute(db1.pool())
                .await;
            }
            'S' if !convs.is_empty() => {
                m_idx += 1;
                let slot = m_idx % convs.len();
                let (cid, seq) = &mut convs[slot];
                let sid = format!("fs-{m_idx}");
                let tok = format!("sentinelsteer{m_idx}");
                let entry = SteerEntry {
                    origin: InputOrigin::UnknownHistorical,
                    text: tok.clone(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: sid.clone(),
                    user_agent: None,
                    skill_invocation: None,
                };
                if db1
                    .append_steering_entry(cid, &entry, &format!("fp-{sid}"))
                    .await
                    .is_ok()
                {
                    let drained = Message {
                        message_id: sid.clone(),
                        origin: InputOrigin::UnknownHistorical,
                        conversation_id: cid.clone(),
                        sequence_id: *seq,
                        message_type: MessageType::User,
                        content: MessageContent::user(&tok),
                        display_data: None,
                        usage_data: None,
                        created_at: phoenix_time::utc_now(),
                    };
                    if db1
                        .commit_steering_drain(
                            cid,
                            &[drained],
                            &ConvState::Idle,
                            phoenix_time::utc_now(),
                        )
                        .await
                        .is_ok()
                    {
                        msg_ids.push((cid.clone(), sid));
                        *seq += 1;
                    }
                }
            }
            'X' if !convs.is_empty() => {
                // Prefer deleting a conversation that actually contains indexed messages
                // so FTS cascade/orphan-pruning cleanup is exercised under disk faults.
                let idx = convs.iter().position(|(_, seq)| *seq > 1).unwrap_or(0);
                let cid = convs[idx].0.clone();
                if db1.delete_conversation(&cid).await.is_ok() {
                    convs.remove(idx);
                    msg_ids.retain(|(c, _)| c != &cid);
                }
            }
            'L' => {
                // Inject simulated locator corruption: drop one message_fts row without updating message_fts_rows
                let _ = sqlx::query(
                    "DELETE FROM message_fts WHERE rowid IN (SELECT rowid FROM message_fts LIMIT 1)",
                )
                .execute(db1.pool())
                .await;
            }
            'R' => {
                let h = db2.as_ref().unwrap_or(&db1);
                let ret = Fts5Retriever::new(h.pool().clone(), h.sqlite_workload_collector.clone());
                let _ = ret.reconcile().await;
            }
            'Q' => {
                let ret =
                    Fts5Retriever::new(db1.pool().clone(), db1.sqlite_workload_collector.clone());
                let _ = ret
                    .retrieve(RetrievalRequest::natural_language(
                        "sentinelmsg1",
                        RetrievalScope::Global,
                        10,
                    ))
                    .await;
            }
            _ => {}
        }
    }

    if let Some(d2) = db2 {
        d2.pool().close().await;
    }
    db1.pool().close().await;
    emit("FTS_DISK_WORKLOAD_DONE");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn fts_verify_and_reconcile_only() {
    let path = db_path();
    let db = Database::open(&path)
        .await
        .unwrap_or_else(|e| panic!("clean reopen failed: {e}"));
    migrations::run_pending_migrations(db.pool())
        .await
        .unwrap_or_else(|e| panic!("clean migrate failed: {e}"));
    let retriever = Fts5Retriever::new(db.pool().clone(), db.sqlite_workload_collector.clone());
    retriever
        .reconcile()
        .await
        .unwrap_or_else(|e| panic!("clean reconcile failed: {e}"));
    assert_fts_exact_convergence(&db).await;
    db.pool().close().await;
    emit("FTS_VERIFY_OK");
}
