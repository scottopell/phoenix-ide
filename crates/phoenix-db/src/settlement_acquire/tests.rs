use super::{reads_before_the_save, settling, SettlementWait};
use crate::{Database, SqliteWorkloadCollector};
use phoenix_time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const ACQUIRE: Duration = Duration::from_secs(2);
const BUDGET: Duration = Duration::from_secs(3);
const BOUND: Duration = Duration::from_secs(20);

/// One connection, so holding it is holding the pool.
async fn database(busy: Duration) -> (tempfile::TempDir, Database, sqlx::SqlitePool) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settling.db");
    let template = Database::open_migrated_for_test(path.to_str().unwrap())
        .await
        .unwrap();
    template.pool().close().await;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .busy_timeout(busy);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .acquire_timeout(ACQUIRE)
        .connect_with(options.clone())
        .await
        .unwrap();
    let other = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    // Opened while nothing contends for it, so only the test's own hold can make
    // an acquire time out.
    drop(pool.acquire().await.unwrap());
    let db = Database::new_with_generated_target_binding(
        pool,
        path.to_str().unwrap().to_owned(),
        SqliteWorkloadCollector::new(),
    );
    (directory, db, other)
}

fn wait(attempts: u32) -> (SettlementWait, CancellationToken) {
    let ended = CancellationToken::new();
    (
        SettlementWait::bounded(ended.clone(), attempts, BUDGET),
        ended,
    )
}

fn retries(db: &Database) -> u64 {
    db.pool_observer().settlement_retries().0
}

async fn bounded<F: std::future::Future>(work: F) -> F::Output {
    phoenix_time::timer::timeout(BOUND, work)
        .await
        .expect("bounded wait")
}

#[tokio::test]
async fn a_connection_that_comes_free_during_the_extra_wait_settles_the_write() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    let held = db.pool().acquire().await.unwrap();
    let (settlement, _ended) = wait(2);
    let release = async {
        while retries(&db) == 0 {
            tokio::task::yield_now().await;
        }
        drop(held);
    };
    let (began, ()) =
        bounded(async { tokio::join!(settling(settlement, db.begin_settlement_write()), release) })
            .await;
    began.unwrap().rollback().await.unwrap();
    assert_eq!(db.pool_observer().settlement_retries(), (1, 0));
}

#[tokio::test]
async fn outside_a_settlement_nothing_waits_again() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    let _held = db.pool().acquire().await.unwrap();
    let started = Instant::now();
    let error = bounded(db.begin_settlement_write()).await.unwrap_err();
    assert!(matches!(error, sqlx::Error::PoolTimedOut));
    assert!(started.elapsed() < ACQUIRE + ACQUIRE / 2);
    assert_eq!(retries(&db), 0);
}

#[tokio::test]
async fn attempts_and_budget_are_shared_by_every_write_of_a_settlement() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    let _held = db.pool().acquire().await.unwrap();
    let (settlement, _ended) = wait(2);
    bounded(settling(settlement, async {
        for _ in 0..3 {
            let (nested, _) = wait(50);
            let error = settling(nested, db.begin_settlement_write())
                .await
                .unwrap_err();
            assert!(matches!(error, sqlx::Error::PoolTimedOut));
        }
    }))
    .await;
    assert_eq!(db.pool_observer().settlement_retries(), (2, 0));
}

/// The budget is far from spent, so only the number of attempts can end this.
#[tokio::test]
async fn the_number_of_attempts_is_bounded_by_itself() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    let _held = db.pool().acquire().await.unwrap();
    let settlement =
        SettlementWait::bounded(CancellationToken::new(), 2, Duration::from_secs(3_600));
    bounded(settling(settlement, db.begin_settlement_write()))
        .await
        .unwrap_err();
    assert_eq!(db.pool_observer().settlement_retries(), (2, 0));
}

#[tokio::test]
async fn an_attempt_gets_only_what_is_left_of_the_budget() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    let _held = db.pool().acquire().await.unwrap();
    let (settlement, _ended) = wait(1_000);
    let started = Instant::now();
    bounded(settling(settlement, db.begin_settlement_write()))
        .await
        .unwrap_err();
    let waited = started.elapsed();
    assert!(waited >= BUDGET, "{waited:?}");
    // The last attempt has one second left; a renewed one would take two.
    assert!(
        waited < ACQUIRE + BUDGET + Duration::from_millis(800),
        "{waited:?}"
    );
}

#[tokio::test]
async fn shutdown_ends_the_wait_without_waiting_out_the_budget() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    let _held = db.pool().acquire().await.unwrap();
    let ended = CancellationToken::new();
    let settlement = SettlementWait::bounded(ended.clone(), 2, Duration::from_secs(3_600));
    let shutdown = async {
        while retries(&db) == 0 {
            tokio::task::yield_now().await;
        }
        ended.cancel();
        Instant::now()
    };
    let (began, cancelled_at) = bounded(async {
        tokio::join!(settling(settlement, db.begin_settlement_write()), shutdown)
    })
    .await;
    assert!(matches!(began.unwrap_err(), sqlx::Error::PoolTimedOut));
    assert!(cancelled_at.elapsed() < ACQUIRE / 2);
    assert_eq!(db.pool_observer().settlement_retries(), (1, 0));
}

#[tokio::test]
async fn an_already_closed_fence_allows_no_further_attempt() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    let _held = db.pool().acquire().await.unwrap();
    let (settlement, ended) = wait(2);
    ended.cancel();
    bounded(settling(settlement, db.begin_settlement_write()))
        .await
        .unwrap_err();
    assert_eq!(retries(&db), 0);
}

/// `BEGIN IMMEDIATE` fails on a held write lock: the connection was acquired.
#[tokio::test]
async fn a_busy_writer_is_never_retried() {
    let (_directory, db, other) = database(Duration::from_millis(50)).await;
    let writer = other.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let (settlement, _ended) = wait(2);
    let error = bounded(settling(settlement, db.begin_settlement_write()))
        .await
        .unwrap_err();
    assert!(error.as_database_error().is_some(), "{error:?}");
    assert_eq!(retries(&db), 0);
    drop(writer);
}

/// A statement after `BEGIN` that times out waiting for the pool is not a
/// settlement's acquire.
#[tokio::test]
async fn a_timeout_after_acquisition_is_never_retried() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    let (settlement, _ended) = wait(2);
    let error = bounded(settling(settlement, async {
        let mut tx = db.begin_settlement_write().await.unwrap();
        sqlx::query("UPDATE conversations SET title = title")
            .execute(&mut *tx)
            .await
            .unwrap();
        // The pool's only connection is this transaction's.
        sqlx::query("SELECT 1")
            .execute(db.pool())
            .await
            .unwrap_err()
    }))
    .await;
    assert!(matches!(error, sqlx::Error::PoolTimedOut));
    assert_eq!(retries(&db), 0);
}

#[tokio::test]
async fn a_closed_pool_is_never_retried() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    db.pool().close().await;
    let (settlement, _ended) = wait(2);
    let error = bounded(settling(settlement, db.begin_settlement_write()))
        .await
        .unwrap_err();
    assert!(matches!(error, sqlx::Error::PoolClosed));
    assert_eq!(retries(&db), 0);
}

#[tokio::test]
async fn an_abandoned_wait_is_no_longer_counted_as_waiting() {
    let (_directory, db, _other) = database(Duration::ZERO).await;
    let _held = db.pool().acquire().await.unwrap();
    let (settlement, _ended) = wait(2);
    let source = db.clone();
    let task = tokio::spawn(settling(settlement, async move {
        source.begin_settlement_write().await.map(drop)
    }));
    bounded(async {
        while db.pool_observer().settlement_retries() != (1, 1) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    task.abort();
    let _ = task.await;
    assert_eq!(db.pool_observer().settlement_retries(), (1, 0));
}

/// The production pool's hooks, so every connection taken is accounted for.
async fn hooked() -> (tempfile::TempDir, Database) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("hooked.db");
    let db = Database::open_for_settlement_wait_test(path.to_str().unwrap(), ACQUIRE).await;
    (directory, db)
}

async fn hold_all(db: &Database) -> Vec<sqlx::pool::PoolConnection<sqlx::Sqlite>> {
    let mut held = Vec::new();
    for _ in 0..db.pool().options().get_max_connections() {
        held.push(db.pool().acquire().await.unwrap());
    }
    held
}

#[derive(Clone, Copy, Debug)]
enum Read {
    ActiveTurn,
    SteeringQueue,
}

async fn read(db: &Database, which: Read) -> crate::DbResult<()> {
    match which {
        Read::ActiveTurn => {
            let conversation = phoenix_workflow::ConversationAuthority("absent".into());
            db.workflow_repository()
                .load_active_runtime_turn(&conversation)
                .await
                .map(drop)
        }
        Read::SteeringQueue => db.get_steering_queue("absent").await.map(drop),
    }
}

const READS: [Read; 2] = [Read::ActiveTurn, Read::SteeringQueue];

#[tokio::test]
async fn each_read_before_the_save_waits_again() {
    for which in READS {
        let (_directory, db) = hooked().await;
        let held = hold_all(&db).await;
        let (settlement, _ended) = wait(2);
        let release = async {
            while retries(&db) == 0 {
                tokio::task::yield_now().await;
            }
            drop(held);
        };
        let reading = Box::pin(settling(
            settlement,
            reads_before_the_save(read(&db, which)),
        ));
        let (outcome, ()) = bounded(async { tokio::join!(reading, release) }).await;
        outcome.unwrap_or_else(|error| panic!("{which:?}: {error}"));
        assert_eq!(db.pool_observer().settlement_retries(), (1, 0), "{which:?}");
    }
}

#[tokio::test]
async fn the_same_reads_anywhere_else_fail_at_the_plain_timeout() {
    for which in READS {
        let (_directory, db) = hooked().await;
        let _held = hold_all(&db).await;
        let (settlement, _ended) = wait(2);
        let started = Instant::now();
        // In a settlement but not before its save; before a save but not settling.
        bounded(settling(settlement, read(&db, which)))
            .await
            .unwrap_err();
        bounded(reads_before_the_save(read(&db, which)))
            .await
            .unwrap_err();
        bounded(read(&db, which)).await.unwrap_err();
        assert!(started.elapsed() < ACQUIRE * 3 + ACQUIRE / 2, "{which:?}");
        assert_eq!(retries(&db), 0, "{which:?}");
    }
}

/// One attempt each would be four waits; the shared two attempts are spent by the
/// first read, and the rest fail at the plain timeout.
#[tokio::test]
async fn the_reads_and_the_save_share_one_budget() {
    let (_directory, db) = hooked().await;
    let _held = hold_all(&db).await;
    let (settlement, _ended) = wait(2);
    bounded(settling(settlement, async {
        for which in READS {
            reads_before_the_save(read(&db, which)).await.unwrap_err();
        }
        db.begin_settlement_write().await.unwrap_err();
    }))
    .await;
    assert_eq!(db.pool_observer().settlement_retries(), (2, 0));
}

#[tokio::test]
async fn the_time_one_read_waited_is_gone_for_the_next() {
    let (_directory, db) = hooked().await;
    let held = hold_all(&db).await;
    let (settlement, _ended) = wait(1_000);
    let started = Instant::now();
    bounded(settling(settlement, async {
        for which in READS {
            reads_before_the_save(read(&db, which)).await.unwrap_err();
        }
    }))
    .await;
    // Both plain waits, and the budget once.
    assert!(started.elapsed() < ACQUIRE * 2 + BUDGET + Duration::from_millis(800));
    drop(held);
}

#[tokio::test]
async fn reads_then_a_save_wait_until_the_save_began_and_never_after() {
    let (_directory, db) = hooked().await;
    let (settlement, _ended) = wait(2);
    bounded(settling(settlement, async {
        for which in READS {
            reads_before_the_save(read(&db, which)).await.unwrap();
        }
        // Reads alone issue nothing: the save may still wait.
        let held = hold_all_accounted(&db).await;
        let release = async {
            while retries(&db) == 0 {
                tokio::task::yield_now().await;
            }
            drop(held);
        };
        let (began, ()) = tokio::join!(db.begin_settlement_write(), release);
        began.unwrap().rollback().await.unwrap();
        let _held = hold_all_accounted(&db).await;
        db.begin_settlement_write().await.unwrap_err();
        for which in READS {
            reads_before_the_save(read(&db, which)).await.unwrap_err();
        }
    }))
    .await;
    assert_eq!(db.pool_observer().settlement_retries(), (1, 0));
}

/// The test's own hold, taken inside the settlement's task, is not the settlement's.
async fn hold_all_accounted(db: &Database) -> Vec<sqlx::pool::PoolConnection<sqlx::Sqlite>> {
    super::ACCOUNTED.scope((), hold_all(db)).await
}

/// A write this module does not know, made earlier in the settlement.
#[tokio::test]
async fn any_other_connection_of_the_settlement_ends_its_waiting() {
    let (_directory, db) = hooked().await;
    let (settlement, _ended) = wait(2);
    bounded(settling(settlement, async {
        sqlx::query("UPDATE conversations SET title = title")
            .execute(db.pool())
            .await
            .unwrap();
        let _held = hold_all_accounted(&db).await;
        db.begin_settlement_write().await.unwrap_err();
        for which in READS {
            reads_before_the_save(read(&db, which)).await.unwrap_err();
        }
    }))
    .await;
    assert_eq!(retries(&db), 0);
}

#[tokio::test]
async fn shutdown_ends_a_reads_wait_at_once() {
    for which in READS {
        let (_directory, db) = hooked().await;
        let _held = hold_all(&db).await;
        let (settlement, ended) = wait(2);
        let shutdown = async {
            while retries(&db) == 0 {
                tokio::task::yield_now().await;
            }
            ended.cancel();
            Instant::now()
        };
        let reading = Box::pin(settling(
            settlement,
            reads_before_the_save(read(&db, which)),
        ));
        let (outcome, cancelled_at) = bounded(async { tokio::join!(reading, shutdown) }).await;
        outcome.unwrap_err();
        assert!(cancelled_at.elapsed() < ACQUIRE / 2, "{which:?}");
        assert_eq!(db.pool_observer().settlement_retries(), (1, 0), "{which:?}");
    }
}

/// Each write that settles a completion, up to the point that matters here: it
/// takes its connection before it looks at anything, so the rows may be absent.
#[derive(Clone, Copy, Debug)]
enum Write {
    State,
    SteeringDrain,
    ToolRoundWithObligation,
    ToolRoundAndState,
    StateAndReplay,
    ChildTerminal,
    ParentAcceptance,
}

const WRITES: [Write; 7] = [
    Write::State,
    Write::SteeringDrain,
    Write::ToolRoundWithObligation,
    Write::ToolRoundAndState,
    Write::StateAndReplay,
    Write::ChildTerminal,
    Write::ParentAcceptance,
];

async fn write(db: &Database, which: Write) {
    let state = crate::ConvState::Idle;
    let now = phoenix_time::utc_now();
    let assistant = crate::Message {
        origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
        message_id: "assistant".into(),
        conversation_id: "absent".into(),
        sequence_id: 1,
        message_type: crate::MessageType::Agent,
        content: crate::MessageContent::agent(vec![]),
        display_data: None,
        usage_data: None,
        created_at: now,
    };
    match which {
        Write::State => drop(db.update_conversation_state_at("absent", &state, now).await),
        Write::SteeringDrain => drop(
            db.commit_steering_drain("absent", &[assistant], &state, now)
                .await,
        ),
        Write::ToolRoundWithObligation => {
            let obligation = crate::workflow::DirectTurnTerminalObligationInput {
                turn_id: phoenix_workflow::TurnAuthorityId(1),
                expected_generation: 0,
                terminal: phoenix_workflow::TurnTerminal::Cancelled,
                projection: crate::workflow::PersistedConversationProjection {
                    state,
                    state_updated_at: now,
                },
                response_message_id: None,
            };
            drop(
                db.persist_tool_round_with_terminal_obligation_at_cut(
                    "absent",
                    &assistant,
                    &[],
                    &obligation,
                    crate::TerminalEvidenceTransactionCut::None,
                )
                .await,
            );
        }
        Write::ToolRoundAndState => drop(
            db.persist_tool_round_and_state("absent", &assistant, &[], &state, now)
                .await,
        ),
        Write::StateAndReplay => drop(
            db.update_state_and_replay(
                "absent",
                &state,
                now,
                &phoenix_core::domain::provider_replay::ProviderReplayUpdate::Clear,
            )
            .await,
        ),
        Write::ChildTerminal => drop(
            db.update_child_state_and_record_sub_agent_terminal(
                "absent",
                &state,
                now,
                crate::sub_agent_lifecycle::SubAgentTerminalCause::SubmitResult,
                now,
            )
            .await,
        ),
        Write::ParentAcceptance => drop(
            db.update_parent_state_and_accept_sub_agent("absent", &state, now, "child", now)
                .await,
        ),
    }
}

#[tokio::test]
async fn each_write_of_a_settlement_waits_again() {
    for which in WRITES {
        let (_directory, db) = hooked().await;
        let held = hold_all(&db).await;
        let (settlement, _ended) = wait(2);
        let finished = std::cell::Cell::new(false);
        let writing = async {
            Box::pin(settling(settlement, write(&db, which))).await;
            finished.set(true);
        };
        let release = async {
            while retries(&db) == 0 && !finished.get() {
                tokio::task::yield_now().await;
            }
            drop(held);
        };
        bounded(async { tokio::join!(writing, release) }).await;
        assert_eq!(db.pool_observer().settlement_retries(), (1, 0), "{which:?}");
    }
}
