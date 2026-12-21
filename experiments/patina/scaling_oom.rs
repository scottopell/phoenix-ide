use crate::migrations;
use crate::retrieval::{Fts5Retriever, MessageRetriever, RetrievalRequest, RetrievalScope};
use crate::Database;
use phoenix_core::domain::db_schema::MessageContent;
use std::io::Write as _;

fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn sqlite_scaling_curve() {
    let n: usize = std::env::args()
        .find_map(|a| a.strip_prefix("--skip=n:").map(|s| s.parse().unwrap()))
        .unwrap_or(100);
    let msg_bytes: usize = std::env::var("PHOENIX_SCALE_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1024);
    let path =
        std::env::var("PHOENIX_PATINA_DB").unwrap_or_else(|_| "/work/phoenix.db".to_string());

    let db = Database::open(&path).await.expect("open db");
    migrations::run_pending_migrations(db.pool())
        .await
        .expect("migrate");
    db.create_conversation(
        "scale-conv",
        "scale-conv",
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .expect("create scale-conv");

    let pad = "a".repeat(msg_bytes.saturating_sub(48));

    // Phase 1: Append N messages (realistic user/agent/tool mix)
    let t_append = phoenix_time::Instant::now();
    for i in 1..=n {
        let content = match i % 3 {
            1 => MessageContent::user(format!("userturn{i:04} searchneedle{i:04} {pad}")),
            2 => MessageContent::agent(vec![phoenix_core::domain::llm_types::ContentBlock::text(
                format!("agentreply{i:04} {pad}"),
            )]),
            _ => MessageContent::tool(
                format!("call-{i}"),
                format!("tooloutput{i:04} {pad}"),
                false,
            ),
        };
        db.add_message_with_seq(
            &format!("sc-m-{i}"),
            "scale-conv",
            i as i64,
            &content,
            None,
            None,
        )
        .await
        .expect("add_message_with_seq");
    }
    let append_ms = t_append.elapsed().as_secs_f64() * 1000.0;

    // Phase 2: Full transcript load (models SSE init / UI page open)
    let t_load = phoenix_time::Instant::now();
    let all = db.get_messages("scale-conv").await.expect("get_messages");
    assert_eq!(all.len(), n);
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;

    // Phase 3: Incremental tail read (models SSE cursor reconnect for last 5 messages)
    let t_tail = phoenix_time::Instant::now();
    let tail_after = (n.saturating_sub(5)) as i64;
    let tail = db
        .get_messages_after("scale-conv", tail_after)
        .await
        .expect("get_messages_after");
    assert_eq!(tail.len(), n.min(5));
    let tail_ms = t_tail.elapsed().as_secs_f64() * 1000.0;

    // Phase 4: FTS5 search + reconcile() cost at scale N
    let retriever = Fts5Retriever::new(db.pool().clone(), db.sqlite_workload_collector.clone());
    let t_search = phoenix_time::Instant::now();
    let needle_idx = ((n.saturating_sub(1)) / 3) * 3 + 1;
    let needle = format!("searchneedle{needle_idx:04}");
    let hits = retriever
        .retrieve(RetrievalRequest::natural_language(
            &needle,
            RetrievalScope::Global,
            10,
        ))
        .await
        .expect("fts retrieve");
    assert!(!hits.is_empty(), "expected FTS hit for {needle}");
    let search_ms = t_search.elapsed().as_secs_f64() * 1000.0;

    let t_reconcile = phoenix_time::Instant::now();
    retriever.reconcile().await.expect("fts reconcile");
    let reconcile_ms = t_reconcile.elapsed().as_secs_f64() * 1000.0;

    emit(&format!(
        "SCALE n={n} bytes={msg_bytes} append_ms={append_ms:.2} load_ms={load_ms:.2} tail_ms={tail_ms:.2} search_ms={search_ms:.2} reconcile_ms={reconcile_ms:.2}"
    ));
    db.pool().close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn sqlite_large_tool_oom_survival() {
    let path =
        std::env::var("PHOENIX_PATINA_DB").unwrap_or_else(|_| "/work/phoenix.db".to_string());
    let Ok(db) = Database::open(&path).await else {
        emit("OOM_OPEN_ERR_CLEAN");
        return;
    };
    if migrations::run_pending_migrations(db.pool()).await.is_err() {
        emit("OOM_MIGRATE_ERR_CLEAN");
        return;
    }
    if db
        .create_conversation(
            "oom-conv",
            "oom-conv",
            "/tmp",
            true,
            None,
            Some("claude-sonnet-5-5"),
        )
        .await
        .is_err()
    {
        emit("OOM_CREATE_ERR_CLEAN");
        return;
    }

    // Write 12 large (64 KiB) tool outputs + transcript reads + FTS searches under memory pressure.
    // Under ENOMEM / mem-limit, either operations return Err cleanly or the process aborts;
    // in ALL cases the out-of-band verifier asserts `/work/phoenix.db` has zero corruption!
    let big = "Z".repeat(64 * 1024);
    for i in 1..=12i64 {
        let content = MessageContent::tool(
            format!("oom-call-{i}"),
            format!("oomneedle{i} {big}"),
            false,
        );
        let _ = db
            .add_message_with_seq(&format!("oom-m-{i}"), "oom-conv", i, &content, None, None)
            .await;
        if i % 4 == 0 {
            let _ = db.get_messages("oom-conv").await;
        }
    }
    let retriever = Fts5Retriever::new(db.pool().clone(), db.sqlite_workload_collector.clone());
    let _ = retriever.reconcile().await;
    db.pool().close().await;
    emit("OOM_WORKLOAD_DONE");
}
