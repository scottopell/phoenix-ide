use crate::migrations;
use crate::retrieval::{Fts5Retriever, MessageRetriever, RetrievalRequest, RetrievalScope};
use crate::Database;
use phoenix_core::domain::db_schema::{InputOrigin, MessageContent};
use phoenix_core::domain::sm_event::SteerEntry;
use phoenix_core::domain::sm_state::ConvState;
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

#[derive(Debug, Clone)]
struct ContentionSpec {
    writers: usize,
    readers: usize,
    reconcilers: usize,
    msg_bytes: usize,
    writes_per_worker: usize,
}

impl ContentionSpec {
    fn parse(s: &str) -> Self {
        let p: Vec<&str> = s.split(',').collect();
        assert_eq!(
            p.len(),
            5,
            "expected writers,readers,reconcilers,msg_bytes,writes_per_worker"
        );
        Self {
            writers: p[0].parse().unwrap(),
            readers: p[1].parse().unwrap(),
            reconcilers: p[2].parse().unwrap(),
            msg_bytes: p[3].parse().unwrap(),
            writes_per_worker: p[4].parse().unwrap(),
        }
    }
}

fn record_db_error(
    err: &impl std::fmt::Display,
    busy_errors: &AtomicUsize,
    other_errors: &AtomicUsize,
) {
    let s = err.to_string().to_lowercase();
    if s.contains("locked") || s.contains("busy") {
        busy_errors.fetch_add(1, Ordering::Relaxed);
    } else {
        other_errors.fetch_add(1, Ordering::Relaxed);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "run via experiments/patina"]
async fn sqlite_pool_contention_probe() {
    let spec_str = std::env::args()
        .find_map(|a| a.strip_prefix("--skip=w:").map(ToOwned::to_owned))
        .unwrap_or_else(|| "10,6,2,2048,4".to_string());
    let spec = ContentionSpec::parse(&spec_str);
    let path =
        std::env::var("PHOENIX_PATINA_DB").unwrap_or_else(|_| "/work/phoenix.db".to_string());

    let db = Arc::new(Database::open(&path).await.expect("open db"));
    migrations::run_pending_migrations(db.pool())
        .await
        .expect("migrate");

    // Pre-create all conversations so contention measures steady-state runtime traffic
    db.create_conversation(
        "stop-probe",
        "stop-probe",
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .expect("create stop-probe");

    for w in 0..spec.writers {
        let cid = format!("cw-{w}");
        db.create_conversation(&cid, &cid, "/tmp", true, None, Some("claude-sonnet-5-5"))
            .await
            .expect("create writer conv");
    }

    let payload = "x".repeat(spec.msg_bytes.max(32));
    let busy_errors = Arc::new(AtomicUsize::new(0));
    let other_errors = Arc::new(AtomicUsize::new(0));
    let max_write_us = Arc::new(AtomicU64::new(0));
    let max_stop_us = Arc::new(AtomicU64::new(0));
    // +2: Stop-write probe + coordinator (measures guest contention phase strictly after barrier)
    let barrier = Arc::new(tokio::sync::Barrier::new(
        spec.writers + spec.readers + spec.reconcilers + 2,
    ));

    let mut handles = Vec::new();

    // Concurrent writers (messages + steering enqueues)
    for w in 0..spec.writers {
        let db = Arc::clone(&db);
        let barrier = Arc::clone(&barrier);
        let payload = payload.clone();
        let busy_errors = Arc::clone(&busy_errors);
        let other_errors = Arc::clone(&other_errors);
        let max_write_us = Arc::clone(&max_write_us);
        let writes = spec.writes_per_worker;
        handles.push(tokio::spawn(async move {
            let cid = format!("cw-{w}");
            barrier.wait().await;
            for i in 0..writes {
                let t0 = phoenix_time::Instant::now();
                let res = db
                    .add_message_with_seq(
                        &format!("m-{w}-{i}"),
                        &cid,
                        (i + 1) as i64,
                        &MessageContent::user(format!("token{w}_{i} {payload}")),
                        None,
                        None,
                    )
                    .await;
                let elapsed_us = t0.elapsed().as_micros() as u64;
                max_write_us.fetch_max(elapsed_us, Ordering::Relaxed);
                if let Err(e) = res {
                    record_db_error(&e, &busy_errors, &other_errors);
                }
                if i % 2 == 0 {
                    let steer = SteerEntry {
                        origin: InputOrigin::UnknownHistorical,
                        text: format!("steer-{w}-{i}"),
                        llm_text: None,
                        images: vec![],
                        files: vec![],
                        message_id: format!("st-{w}-{i}"),
                        user_agent: None,
                        skill_invocation: None,
                    };
                    if let Err(e) = db
                        .append_steering_entry(&cid, &steer, &format!("fp-{w}-{i}"))
                        .await
                    {
                        record_db_error(&e, &busy_errors, &other_errors);
                    }
                }
            }
        }));
    }

    // Concurrent readers (list_conversations + FTS search + get_messages — models UI & scanner)
    for r in 0..spec.readers {
        let db = Arc::clone(&db);
        let barrier = Arc::clone(&barrier);
        let busy_errors = Arc::clone(&busy_errors);
        let other_errors = Arc::clone(&other_errors);
        let writers = spec.writers.max(1);
        let iters = spec.writes_per_worker;
        handles.push(tokio::spawn(async move {
            let ret = Fts5Retriever::new(db.pool().clone(), db.sqlite_workload_collector.clone());
            barrier.wait().await;
            for i in 0..iters {
                let cid = format!("cw-{}", (r + i) % writers);
                if let Err(e) = db.get_messages(&cid).await {
                    record_db_error(&e, &busy_errors, &other_errors);
                }
                if let Err(e) = db.list_conversations().await {
                    record_db_error(&e, &busy_errors, &other_errors);
                }
                if let Err(e) = ret
                    .retrieve(RetrievalRequest::natural_language(
                        &format!("token{}_0", r % writers),
                        RetrievalScope::Global,
                        10,
                    ))
                    .await
                {
                    record_db_error(&e, &busy_errors, &other_errors);
                }
            }
        }));
    }

    // Concurrent FTS reconcilers
    for _ in 0..spec.reconcilers {
        let db = Arc::clone(&db);
        let barrier = Arc::clone(&barrier);
        let busy_errors = Arc::clone(&busy_errors);
        let other_errors = Arc::clone(&other_errors);
        handles.push(tokio::spawn(async move {
            let ret = Fts5Retriever::new(db.pool().clone(), db.sqlite_workload_collector.clone());
            barrier.wait().await;
            if let Err(e) = ret.reconcile().await {
                record_db_error(&e, &busy_errors, &other_errors);
            }
        }));
    }

    // High-priority Stop-write latency probe (3 state updates during peak contention)
    {
        let db = Arc::clone(&db);
        let barrier = Arc::clone(&barrier);
        let busy_errors = Arc::clone(&busy_errors);
        let other_errors = Arc::clone(&other_errors);
        let max_stop_us = Arc::clone(&max_stop_us);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            for step in 0..3u32 {
                let st = if step % 2 == 0 {
                    ConvState::LlmRequesting { attempt: 1 }
                } else {
                    ConvState::Idle
                };
                let t0 = phoenix_time::Instant::now();
                let res = db.update_conversation_state("stop-probe", &st).await;
                let elapsed_us = t0.elapsed().as_micros() as u64;
                max_stop_us.fetch_max(elapsed_us, Ordering::Relaxed);
                if let Err(e) = res {
                    record_db_error(&e, &busy_errors, &other_errors);
                }
                phoenix_time::timer::sleep(Duration::from_millis(5)).await;
            }
        }));
    }

    barrier.wait().await;
    let t_contention = phoenix_time::Instant::now();
    for h in handles {
        h.await.expect("contention task panicked");
    }
    let contention_ms = t_contention.elapsed().as_secs_f64() * 1000.0;

    let busy = busy_errors.load(Ordering::Relaxed);
    let other = other_errors.load(Ordering::Relaxed);
    let stop_ms = max_stop_us.load(Ordering::Relaxed) as f64 / 1000.0;
    let write_ms = max_write_us.load(Ordering::Relaxed) as f64 / 1000.0;
    emit(&format!(
        "CONTENTION spec={spec_str} stop_max_ms={stop_ms:.2} write_max_ms={write_ms:.2} contention_ms={contention_ms:.2} busy_errors={busy} other_errors={other}"
    ));

    // Zero SQLITE_BUSY exhaustion allowed under normal concurrency!
    assert_eq!(
        busy, 0,
        "SQLITE_BUSY / pool starvation detected! busy_errors={busy} spec={spec_str} stop_max_ms={stop_ms:.2} write_max_ms={write_ms:.2}"
    );
    assert_eq!(other, 0, "unexpected DB errors={other} spec={spec_str}");
    db.pool().close().await;
}
