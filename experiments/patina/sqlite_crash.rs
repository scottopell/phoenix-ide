use crate::migrations;
use crate::reminders::{CreateReminderInput, ReminderChange, RescheduleReminderInput};
use crate::sub_agent_lifecycle::{
    SubAgentBatchAdmission, SubAgentExecutionAuthority, SubAgentRunAdmission, SubAgentTerminalCause,
};
use crate::Database;
use phoenix_core::domain::db_schema::{InputOrigin, Message, MessageContent, MessageType};
use phoenix_core::domain::reminder::{
    Reminder, ReminderText, ReminderTimestampUs, ReminderTimezone,
};
use phoenix_core::domain::sm_event::SteerEntry;
use phoenix_core::domain::sm_state::ConvState;
use std::collections::HashSet;
use std::io::Write as _;

fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

fn patina_boot() -> u32 {
    std::env::var("PATINA_BOOT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
}

fn db_path(default: &str) -> String {
    std::env::var("PHOENIX_PATINA_DB").unwrap_or_else(|_| default.to_string())
}

fn reminder_time(secs: i64) -> ReminderTimestampUs {
    ReminderTimestampUs::parse(secs * 1_000_000).unwrap()
}

fn reminder_input(conv_id: &str, key: &str, due_secs: i64) -> CreateReminderInput {
    let hex_key: String = key.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let fp = format!("{hex_key:0<64}");
    CreateReminderInput {
        source_transcript_id: conv_id.to_string(),
        source_message_id: format!("assistant-{key}"),
        source_tool_use_id: format!("tool-{key}"),
        request_fingerprint: fp[..64].to_string(),
        text: ReminderText::parse(format!("reminder-{key}")).unwrap(),
        due_at_us: reminder_time(due_secs),
        timezone: ReminderTimezone::parse("UTC").unwrap(),
        now_us: reminder_time(10),
    }
}

fn sub_batch(
    batch_id: &str,
    parent: &str,
    qualified: bool,
    runs: &[(&str, SubAgentExecutionAuthority)],
) -> SubAgentBatchAdmission {
    SubAgentBatchAdmission {
        batch_id: batch_id.to_string(),
        parent_conversation_id: parent.to_string(),
        parallel_work_qualified: qualified,
        runs: runs
            .iter()
            .map(|(child, auth)| SubAgentRunAdmission {
                child_conversation_id: (*child).to_string(),
                execution_authority: *auth,
            })
            .collect(),
    }
}

async fn verify_all_invariants(db: &Database, emit_recovered: bool) {
    // 1. SQLite physical & structural integrity on a fresh connection
    // (avoids upstream SQLite FTS5 bug where reusing a pooled connection that
    // previously ran PRAGMA integrity_check before another connection wrote to
    // message_fts reports a false-positive fts5 checksum mismatch).
    {
        use sqlx::Connection as _;
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&db.path)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(5));
        let mut fresh = sqlx::SqliteConnection::connect_with(&opts)
            .await
            .expect("fresh connection for PRAGMA integrity_check failed");
        let integrity: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_all(&mut fresh)
            .await
            .expect("PRAGMA integrity_check query failed");
        assert_eq!(
            integrity,
            vec!["ok".to_string()],
            "SQLite integrity_check failed: {integrity:?}"
        );
        let fk_rows = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&mut fresh)
            .await
            .expect("PRAGMA foreign_key_check query failed");
        assert!(
            fk_rows.is_empty(),
            "SQLite foreign_key_check found {} violation(s)",
            fk_rows.len()
        );
        let _ = fresh.close().await;
    }

    // 3. Monotonic, duplicate-free message sequence_ids per conversation
    let conv_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM conversations ORDER BY id")
        .fetch_all(db.pool())
        .await
        .expect("select conversations");
    for conv_id in &conv_ids {
        if emit_recovered {
            emit(&format!("RECOVERED conv:{conv_id}"));
        }
        let msgs: Vec<(String, i64)> = sqlx::query_as(
            "SELECT message_id, sequence_id FROM messages WHERE conversation_id = ?1 ORDER BY sequence_id ASC",
        )
        .bind(conv_id)
        .fetch_all(db.pool())
        .await
        .expect("select messages");
        let mut prev_seq = 0i64;
        for (mid, seq) in &msgs {
            assert!(
                *seq > prev_seq,
                "non-monotonic or duplicate sequence_id in {conv_id}: prev={prev_seq} curr={seq}"
            );
            prev_seq = *seq;
            if emit_recovered {
                emit(&format!("RECOVERED msg:{mid}"));
            }
        }

        // 4. Steering consistency: no message_id may exist in BOTH steering_messages AND messages
        let steering_ids: Vec<String> = sqlx::query_scalar(
            "SELECT message_id FROM steering_messages WHERE conversation_id = ?1",
        )
        .bind(conv_id)
        .fetch_all(db.pool())
        .await
        .expect("select steering_messages");
        let msg_set: HashSet<&str> = msgs.iter().map(|(id, _)| id.as_str()).collect();
        for sid in &steering_ids {
            assert!(
                !msg_set.contains(sid.as_str()),
                "steering message {sid} duplicated in both steering_messages and messages for {conv_id}"
            );
            if emit_recovered {
                emit(&format!("RECOVERED steer_pending:{sid}"));
            }
        }
        let receipt_ids: Vec<String> = sqlx::query_scalar(
            "SELECT message_id FROM steering_acceptance_receipts WHERE conversation_id = ?1",
        )
        .bind(conv_id)
        .fetch_all(db.pool())
        .await
        .expect("select steering_acceptance_receipts");
        for rid in &receipt_ids {
            if emit_recovered {
                emit(&format!("RECOVERED steer_receipt:{rid}"));
            }
        }
    }

    // 5. Unqualified parent single-writer sub-agent invariant:
    // Every non-parallel-qualified parent may have AT MOST 1 active (terminal_at IS NULL)
    // write_capable sub-agent run at any point in time.
    let active_unqualified: Vec<(String, i64)> = sqlx::query_as(
        "SELECT b.parent_conversation_id, COUNT(*) \
         FROM sub_agent_runs r \
         JOIN sub_agent_batches b ON b.batch_id = r.batch_id \
         WHERE b.parallel_work_qualified = 0 \
           AND r.execution_authority = 'write_capable' \
           AND r.parent_accepted_at_unix_micros IS NULL \
         GROUP BY b.parent_conversation_id",
    )
    .fetch_all(db.pool())
    .await
    .expect("select active unqualified writers");
    for (parent_id, active_count) in active_unqualified {
        assert!(
            active_count <= 1,
            "INVARIANT VIOLATION: unqualified parent {parent_id} has {active_count} active write_capable runs"
        );
    }

    // Emit recovered sub-agent batches and terminal runs
    if emit_recovered {
        let batches: Vec<String> =
            sqlx::query_scalar("SELECT batch_id FROM sub_agent_batches ORDER BY batch_id")
                .fetch_all(db.pool())
                .await
                .expect("select sub_agent_batches");
        for b in batches {
            emit(&format!("RECOVERED batch:{b}"));
        }
        let terminals: Vec<String> = sqlx::query_scalar(
            "SELECT child_conversation_id FROM sub_agent_runs WHERE terminal_at_unix_micros IS NOT NULL",
        )
        .fetch_all(db.pool())
        .await
        .expect("select terminal runs");
        for child in terminals {
            emit(&format!("RECOVERED sub_terminal:{child}"));
        }
    }

    // 6. Reminders invariant: valid state, never both due and cancelled, non-empty text
    let reminders: Vec<(String, String, Option<i64>, Option<i64>)> =
        sqlx::query_as("SELECT id, text, occurred_at_us, cancelled_at_us FROM reminders")
            .fetch_all(db.pool())
            .await
            .expect("select reminders");
    for (rid, text, due_at, cancelled_at) in reminders {
        assert!(!text.is_empty(), "reminder {rid} lost text");
        assert!(
            !(due_at.is_some() && cancelled_at.is_some()),
            "INVARIANT VIOLATION: reminder {rid} is both due AND cancelled"
        );
        if emit_recovered {
            emit(&format!("RECOVERED rem:{rid}"));
            if due_at.is_some() {
                emit(&format!("RECOVERED rem_due:{rid}"));
            }
            if cancelled_at.is_some() {
                emit(&format!("RECOVERED rem_cancel:{rid}"));
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn sqlite_seed_db() {
    let path = db_path("/work/phoenix.db");
    let db = Database::open(&path).await.expect("open seed db");
    migrations::run_pending_migrations(db.pool())
        .await
        .expect("migrate seed db");
    // Checkpoint WAL into main db so the seed directory is self-contained
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(db.pool())
        .await
        .expect("checkpoint seed db");
    verify_all_invariants(&db, false).await;
    db.pool().close().await;
    emit("SEED_OK");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn sqlite_migration_crash() {
    let boot = patina_boot();
    let path = db_path("/work/migrate.db");
    let db = Database::open(&path)
        .await
        .unwrap_or_else(|e| panic!("boot {boot}: Database::open failed after crash/kill: {e}"));
    migrations::run_pending_migrations(db.pool())
        .await
        .unwrap_or_else(|e| {
            panic!("boot {boot}: run_pending_migrations failed after crash/kill: {e}")
        });
    verify_all_invariants(&db, false).await;

    let conv_id = format!("conv-boot-{boot}");
    db.create_conversation(&conv_id, &conv_id, "/tmp", true, None, Some("gpt-6.2-sol"))
        .await
        .unwrap_or_else(|e| panic!("boot {boot}: create_conversation failed: {e}"));
    db.add_message_with_seq(
        &format!("msg-boot-{boot}"),
        &conv_id,
        1,
        &MessageContent::user("hello after migration"),
        None,
        None,
    )
    .await
    .unwrap_or_else(|e| panic!("boot {boot}: add_message_with_seq failed: {e}"));
    verify_all_invariants(&db, false).await;
    db.pool().close().await;
    emit(&format!("MIGRATION_BOOT_OK {boot}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn sqlite_workload_crash() {
    let boot = patina_boot();
    let path = db_path("/work/phoenix.db");

    if boot >= 2 {
        let db = Database::open(&path)
            .await
            .unwrap_or_else(|e| panic!("boot {boot}: Database::open failed on recovery: {e}"));
        migrations::run_pending_migrations(db.pool())
            .await
            .unwrap_or_else(|e| panic!("boot {boot}: migrations failed on recovery: {e}"));
        verify_all_invariants(&db, true).await;

        // Post-recovery write probe: DB must remain fully writable
        let rec_conv = format!("recovered-conv-{boot}");
        db.create_conversation(
            &rec_conv,
            &rec_conv,
            "/tmp",
            true,
            None,
            Some("gpt-6.2-sol"),
        )
        .await
        .unwrap_or_else(|e| panic!("boot {boot}: post-recovery create_conversation failed: {e}"));
        db.add_message_with_seq(
            &format!("recovered-msg-{boot}"),
            &rec_conv,
            1,
            &MessageContent::user("post-recovery write"),
            None,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("boot {boot}: post-recovery add_message failed: {e}"));
        verify_all_invariants(&db, false).await;
        db.pool().close().await;
        emit(&format!("RECOVERY_OK {boot}"));
        return;
    }

    // Boot 1: open TWO real handles to exercise concurrent multi-table commits + WAL
    let db1 = Database::open(&path).await.expect("boot 1: open db1");
    migrations::run_pending_migrations(db1.pool())
        .await
        .expect("boot 1: migrate db1");
    let db2 = Database::open(&path).await.expect("boot 1: open db2");

    // 1. Create parent & child conversations
    db1.create_conversation("p1", "p1", "/tmp", true, None, Some("gpt-6.2-sol"))
        .await
        .expect("create p1");
    emit("ACK conv:p1");
    for child in ["c1", "c2", "c3"] {
        db1.create_conversation(child, child, "/tmp", false, Some("p1"), Some("gpt-6-luna"))
            .await
            .expect("create child");
        emit(&format!("ACK conv:{child}"));
    }

    // 2. Append messages + update state
    db1.add_message_with_seq(
        "m1",
        "p1",
        1,
        &MessageContent::user("first user turn"),
        None,
        None,
    )
    .await
    .expect("add m1");
    emit("ACK msg:m1");
    db1.update_conversation_state("p1", &ConvState::LlmRequesting { attempt: 1 })
        .await
        .expect("update state");

    // 3. Steering queue: append 2 entries, remove 1, drain 1 atomically into messages
    let steer1 = SteerEntry {
        origin: InputOrigin::UnknownHistorical,
        text: "steer-drain".into(),
        llm_text: None,
        images: vec![],
        files: vec![],
        message_id: "s1".into(),
        user_agent: None,
        skill_invocation: None,
    };
    db1.append_steering_entry("p1", &steer1, "fp-s1")
        .await
        .expect("append s1");
    emit("ACK steer_receipt:s1");

    let steer2 = SteerEntry {
        origin: InputOrigin::UnknownHistorical,
        text: "steer-cancel".into(),
        llm_text: None,
        images: vec![],
        files: vec![],
        message_id: "s2".into(),
        user_agent: None,
        skill_invocation: None,
    };
    db1.append_steering_entry("p1", &steer2, "fp-s2")
        .await
        .expect("append s2");
    emit("ACK steer_receipt:s2");

    assert!(db2
        .remove_steering_entry("p1", "s2")
        .await
        .expect("remove s2"));

    let drained_msg = Message {
        message_id: "s1".into(),
        origin: InputOrigin::UnknownHistorical,
        conversation_id: "p1".into(),
        sequence_id: 2,
        message_type: MessageType::User,
        content: MessageContent::user("steer-drain"),
        display_data: None,
        usage_data: None,
        created_at: phoenix_time::utc_now(),
    };
    db1.commit_steering_drain(
        "p1",
        &[drained_msg],
        &ConvState::Idle,
        phoenix_time::utc_now(),
    )
    .await
    .expect("commit_steering_drain");
    emit("ACK msg:s1");

    // 4. Reminders: create 2 reminders, race promote vs cancel across two handles, reschedule 2nd
    let r1 = db1
        .create_reminder(&reminder_input("p1", "r1", 20))
        .await
        .expect("create r1");
    emit(&format!("ACK rem:{}", r1.id.as_str()));

    let (due_res, cancel_res) = tokio::join!(
        db1.promote_due_reminders(reminder_time(20), 100),
        db2.cancel_reminder("p1", &r1.id, r1.revision, reminder_time(20)),
    );
    let due_list = due_res.expect("promote_due_reminders");
    let cancel_change = cancel_res.expect("cancel_reminder");
    if !due_list.is_empty() {
        assert!(matches!(cancel_change, ReminderChange::AlreadyDue { .. }));
        emit(&format!("ACK rem_due:{}", r1.id.as_str()));
    } else {
        assert!(matches!(cancel_change, ReminderChange::Updated { .. }));
        emit(&format!("ACK rem_cancel:{}", r1.id.as_str()));
    }

    let r2 = db1
        .create_reminder(&reminder_input("p1", "r2", 30))
        .await
        .expect("create r2");
    emit(&format!("ACK rem:{}", r2.id.as_str()));
    let _ = db2
        .reschedule_reminder(&RescheduleReminderInput {
            source_transcript_id: "p1".into(),
            reminder_id: r2.id.clone(),
            expected_revision: r2.revision,
            due_at_us: reminder_time(60),
            timezone: ReminderTimezone::parse("UTC").unwrap(),
            now_us: reminder_time(25),
        })
        .await
        .expect("reschedule r2");

    // 5. Sub-agent single-writer admission race across two handles + settlement + follow-up admission
    let ba = sub_batch(
        "batch-a",
        "p1",
        false,
        &[("c1", SubAgentExecutionAuthority::WriteCapable)],
    );
    let bb = sub_batch(
        "batch-b",
        "p1",
        false,
        &[("c2", SubAgentExecutionAuthority::WriteCapable)],
    );
    let (res_a, res_b) = tokio::join!(
        db1.admit_sub_agent_batch(&ba),
        db2.admit_sub_agent_batch(&bb),
    );
    let (winner_batch, winner_child) = match (res_a.is_ok(), res_b.is_ok()) {
        (true, false) => ("batch-a", "c1"),
        (false, true) => ("batch-b", "c2"),
        other => panic!("unqualified race must have exactly one winner, got {other:?}"),
    };
    emit(&format!("ACK batch:{winner_batch}"));

    db1.update_child_state_and_record_sub_agent_terminal(
        winner_child,
        &ConvState::Completed {
            result: "done".into(),
        },
        phoenix_time::utc_now(),
        SubAgentTerminalCause::SubmitResult,
        phoenix_time::utc_now(),
    )
    .await
    .established()
    .expect("record terminal established")
    .expect("record terminal ok");
    emit(&format!("ACK sub_terminal:{winner_child}"));
    db1.accept_sub_agent_terminal(winner_child, phoenix_time::utc_now())
        .await
        .expect("accept winner terminal");

    // After winner is accepted by parent, another write_capable batch for c3 MUST succeed!
    let bc = sub_batch(
        "batch-c",
        "p1",
        false,
        &[("c3", SubAgentExecutionAuthority::WriteCapable)],
    );
    db2.admit_sub_agent_batch(&bc)
        .await
        .expect("follow-up batch-c after terminal release must succeed");
    emit("ACK batch:batch-c");

    verify_all_invariants(&db1, false).await;
    db2.pool().close().await;
    db1.pool().close().await;
    emit("BOOT1_DONE");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn sqlite_disk_fault_workload() {
    let ops = std::env::args()
        .find_map(|a| a.strip_prefix("--skip=ops:").map(ToOwned::to_owned))
        .unwrap_or_else(|| "CMMSDRWTC".to_string());
    let path = db_path("/work/phoenix.db");

    // Open may fail cleanly under aggressive disk faults; must never panic!
    let Ok(db1) = Database::open(&path).await else {
        emit("OPEN_ERR_CLEAN");
        return;
    };
    if migrations::run_pending_migrations(db1.pool())
        .await
        .is_err()
    {
        emit("MIGRATE_ERR_CLEAN");
        return;
    }
    let db2 = Database::open(&path).await.ok();

    let mut conv_created = false;
    let mut children_created = false;
    let mut next_seq = 1i64;
    let mut msg_idx = 0usize;
    let mut steer_idx = 0usize;
    let mut pending_steers: Vec<String> = Vec::new();
    let mut rem_idx = 0usize;
    let mut active_rem: Option<Reminder> = None;
    let mut batch_idx = 0usize;
    let mut active_child: Option<String> = None;

    for ch in ops.chars() {
        match ch {
            'C' => {
                if !conv_created {
                    if db1
                        .create_conversation("p1", "p1", "/tmp", true, None, Some("gpt-6.2-sol"))
                        .await
                        .is_ok()
                    {
                        conv_created = true;
                    }
                } else if !children_created {
                    let mut all_ok = true;
                    for child in ["c1", "c2", "c3", "c4"] {
                        if db1
                            .create_conversation(
                                child,
                                child,
                                "/tmp",
                                false,
                                Some("p1"),
                                Some("gpt-6-luna"),
                            )
                            .await
                            .is_err()
                        {
                            all_ok = false;
                        }
                    }
                    if all_ok {
                        children_created = true;
                    }
                }
            }
            'M' if conv_created => {
                msg_idx += 1;
                let mid = format!("m-{msg_idx}");
                if db1
                    .add_message_with_seq(
                        &mid,
                        "p1",
                        next_seq,
                        &MessageContent::user(format!("msg {msg_idx}")),
                        None,
                        None,
                    )
                    .await
                    .is_ok()
                {
                    next_seq += 1;
                }
            }
            'S' if conv_created => {
                steer_idx += 1;
                let sid = format!("s-{steer_idx}");
                let entry = SteerEntry {
                    origin: InputOrigin::UnknownHistorical,
                    text: format!("steer-{steer_idx}"),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: sid.clone(),
                    user_agent: None,
                    skill_invocation: None,
                };
                if db1
                    .append_steering_entry("p1", &entry, &format!("fp-{sid}"))
                    .await
                    .is_ok()
                {
                    pending_steers.push(sid);
                }
            }
            'D' if conv_created && !pending_steers.is_empty() => {
                let sid = pending_steers[0].clone();
                let msg = Message {
                    message_id: sid.clone(),
                    origin: InputOrigin::UnknownHistorical,
                    conversation_id: "p1".into(),
                    sequence_id: next_seq,
                    message_type: MessageType::User,
                    content: MessageContent::user("drained"),
                    display_data: None,
                    usage_data: None,
                    created_at: phoenix_time::utc_now(),
                };
                if db1
                    .commit_steering_drain("p1", &[msg], &ConvState::Idle, phoenix_time::utc_now())
                    .await
                    .is_ok()
                {
                    pending_steers.remove(0);
                    next_seq += 1;
                }
            }
            'X' if conv_created && !pending_steers.is_empty() => {
                let sid = pending_steers[0].clone();
                let handle = db2.as_ref().unwrap_or(&db1);
                if handle.remove_steering_entry("p1", &sid).await.is_ok() {
                    pending_steers.remove(0);
                }
            }
            'R' if conv_created => {
                rem_idx += 1;
                if let Ok(r) = db1
                    .create_reminder(&reminder_input("p1", &format!("r-{rem_idx}"), 20))
                    .await
                {
                    active_rem = Some(r);
                }
            }
            'P' if conv_created => {
                if let Some(r) = active_rem.take() {
                    let h2 = db2.as_ref().unwrap_or(&db1);
                    let _ = tokio::join!(
                        db1.promote_due_reminders(reminder_time(20), 100),
                        h2.cancel_reminder("p1", &r.id, r.revision, reminder_time(20)),
                    );
                }
            }
            'W' if children_created => {
                batch_idx += 1;
                let children = ["c1", "c2", "c3", "c4"];
                let c_a = children[(batch_idx * 2) % children.len()];
                let c_b = children[(batch_idx * 2 + 1) % children.len()];
                let ba = sub_batch(
                    &format!("b-{batch_idx}-a"),
                    "p1",
                    false,
                    &[(c_a, SubAgentExecutionAuthority::WriteCapable)],
                );
                let bb = sub_batch(
                    &format!("b-{batch_idx}-b"),
                    "p1",
                    false,
                    &[(c_b, SubAgentExecutionAuthority::WriteCapable)],
                );
                let h2 = db2.as_ref().unwrap_or(&db1);
                let (ra, rb) = tokio::join!(
                    db1.admit_sub_agent_batch(&ba),
                    h2.admit_sub_agent_batch(&bb),
                );
                assert!(
                    !(ra.is_ok() && rb.is_ok()),
                    "BOTH concurrent unqualified writers admitted under disk faults!"
                );
                if ra.is_ok() {
                    active_child = Some(c_a.to_string());
                } else if rb.is_ok() {
                    active_child = Some(c_b.to_string());
                }
            }
            'T' if active_child.is_some() => {
                let child = active_child.clone().unwrap();
                let outcome = db1
                    .update_child_state_and_record_sub_agent_terminal(
                        &child,
                        &ConvState::Completed {
                            result: "done".into(),
                        },
                        phoenix_time::utc_now(),
                        SubAgentTerminalCause::SubmitResult,
                        phoenix_time::utc_now(),
                    )
                    .await;
                if matches!(outcome.established(), Some(Ok(_)))
                    && db1
                        .accept_sub_agent_terminal(&child, phoenix_time::utc_now())
                        .await
                        .is_ok()
                {
                    active_child = None;
                }
            }
            'K' => {
                let _ = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
                    .execute(db1.pool())
                    .await;
            }
            _ => {}
        }
    }

    // Note: PRAGMA integrity_check is run out-of-band (with zero injected faults)
    // via check_disk_integrity.sh so Patina's fs-short pread64 on regular files
    // (which SQLite's unixRead zero-fills in memory) cannot trigger false positives.
    if let Some(d2) = db2 {
        d2.pool().close().await;
    }
    db1.pool().close().await;
    emit("DISK_WORKLOAD_DONE");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn sqlite_verify_db_only() {
    let path = db_path("/work/phoenix.db");
    let db = Database::open(&path)
        .await
        .unwrap_or_else(|e| panic!("clean reopen failed on {path}: {e}"));
    migrations::run_pending_migrations(db.pool())
        .await
        .unwrap_or_else(|e| panic!("clean migrate failed on {path}: {e}"));
    verify_all_invariants(&db, false).await;
    db.pool().close().await;
    emit("VERIFY_OK");
}
