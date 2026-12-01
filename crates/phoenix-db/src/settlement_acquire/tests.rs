use super::{settling, SettlementWait};
use crate::{Database, SqliteWorkloadCollector};
use std::time::{Duration, Instant};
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
    tokio::time::timeout(BOUND, work)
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
