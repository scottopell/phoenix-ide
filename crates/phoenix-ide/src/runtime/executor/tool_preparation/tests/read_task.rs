//! The preparation read's own task: abort, panic, admission and pool hygiene.
use super::super::{admitted_read, PreparationRead};
use futures::FutureExt as _;
use sqlx::Connection as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, Semaphore};

const BOUND: Duration = Duration::from_secs(10);

async fn database(directory: &std::path::Path) -> crate::db::Database {
    crate::db::Database::open_migrated_for_test(directory.join("read.db").to_str().unwrap())
        .await
        .unwrap()
}

/// Every connection can be checked out, begins a fresh write transaction, and
/// sees none of the abandoned one's rows.
async fn assert_pool_is_clean(db: &crate::db::Database) {
    let mut held = Vec::new();
    for _ in 0..db.pool().options().get_max_connections() {
        let mut connection = phoenix_time::timer::timeout(BOUND, db.pool().acquire())
            .await
            .expect("every connection returns to the pool")
            .unwrap();
        let mut tx = connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("no transaction survives the abandoned read");
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM app_settings WHERE key = 'half-written'")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(rows, 0);
        held.push(connection);
    }
    assert_eq!(
        db.tool_preparation_admission().available_permits(),
        phoenix_db::TOOL_PREPARATION_READS
    );
}

async fn half_written(db: &crate::db::Database) -> sqlx::Transaction<'static, sqlx::Sqlite> {
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query("INSERT INTO app_settings (key, value) VALUES ('half-written', 'x')")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn dropping_a_read_mid_transaction_rolls_back_and_returns_its_connection() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let (entered, reached) = oneshot::channel();
    let source = db.clone();
    let read = PreparationRead::<()>::spawn(admitted_read(
        Some(db.tool_preparation_admission()),
        async move {
            let _tx = half_written(&source).await;
            entered.send(()).unwrap();
            std::future::pending::<Result<(), String>>().await
        },
    ));
    reached.await.unwrap();
    drop(read);
    assert_pool_is_clean(&db).await;
}

#[tokio::test]
async fn a_panicking_read_reaches_its_owner_and_leaves_the_pool_clean() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let source = db.clone();
    let mut read = PreparationRead::<()>::spawn(admitted_read(
        Some(db.tool_preparation_admission()),
        async move {
            let _tx = half_written(&source).await;
            assert!(std::hint::black_box(false), "preparation defect");
            Ok::<(), String>(())
        },
    ));
    let finished = std::panic::AssertUnwindSafe(read.finish()).catch_unwind();
    let panic = phoenix_time::timer::timeout(BOUND, finished)
        .await
        .expect("a panicked read must not leave its owner waiting")
        .expect_err("a preparation panic stays a panic of its owner");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"preparation defect"));
    assert_pool_is_clean(&db).await;
}

#[tokio::test]
async fn a_dropped_read_runs_nothing_after_its_owner() {
    let after = Arc::new(AtomicUsize::new(0));
    let (release, gate) = oneshot::channel::<()>();
    let (alive, dropped) = oneshot::channel::<()>();
    let (entered, reached) = oneshot::channel();
    let observed = Arc::clone(&after);
    let read = PreparationRead::<()>::spawn(async move {
        let _alive = alive;
        entered.send(()).unwrap();
        let _ = gate.await;
        observed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    reached.await.unwrap();
    drop(read);
    let _ = release.send(());
    assert!(phoenix_time::timer::timeout(BOUND, dropped)
        .await
        .unwrap()
        .is_err());
    assert_eq!(after.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_read_dropped_while_queued_never_starts_and_leaves_no_permit_behind() {
    let admission = Arc::new(Semaphore::new(1));
    let busy = Arc::clone(&admission).acquire_owned().await.unwrap();
    let started = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&started);
    let (alive, dropped) = oneshot::channel::<()>();
    let read =
        PreparationRead::<()>::spawn(admitted_read(Some(Arc::clone(&admission)), async move {
            let _alive = alive;
            observed.fetch_add(1, Ordering::SeqCst);
            Ok::<(), String>(())
        }));
    tokio::task::yield_now().await;
    drop(read);
    assert!(phoenix_time::timer::timeout(BOUND, dropped)
        .await
        .unwrap()
        .is_err());
    drop(busy);
    assert_eq!(started.load(Ordering::SeqCst), 0);
    assert_eq!(admission.available_permits(), 1);
}

#[tokio::test]
async fn parked_reads_queue_at_the_bound_and_leave_connections_for_everyone_else() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let holding = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Semaphore::new(0));
    let mut reads: Vec<_> = (0..24)
        .map(|_| {
            let (source, holding, gate) = (db.clone(), Arc::clone(&holding), Arc::clone(&gate));
            PreparationRead::spawn(admitted_read(
                Some(db.tool_preparation_admission()),
                async move {
                    let _connection = source.pool().acquire().await.unwrap();
                    holding.fetch_add(1, Ordering::SeqCst);
                    let _open = gate.acquire().await.unwrap();
                    Ok::<_, String>(holding.fetch_sub(1, Ordering::SeqCst))
                },
            ))
        })
        .collect();
    phoenix_time::timer::timeout(BOUND, async {
        while holding.load(Ordering::SeqCst) < phoenix_db::TOOL_PREPARATION_READS {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let limit = db.pool().options().get_max_connections() as usize;
    let mut others = Vec::new();
    for _ in 0..limit - phoenix_db::TOOL_PREPARATION_READS {
        others.push(
            phoenix_time::timer::timeout(BOUND, db.pool().acquire())
                .await
                .expect("queued preparations must not occupy the rest of the pool")
                .unwrap(),
        );
    }
    assert_eq!(
        holding.load(Ordering::SeqCst),
        phoenix_db::TOOL_PREPARATION_READS
    );
    drop(others);
    gate.add_permits(24);
    for read in &mut reads {
        let concurrent = phoenix_time::timer::timeout(BOUND, read.finish())
            .await
            .expect("every queued read is eventually admitted")
            .unwrap();
        assert!(concurrent <= phoenix_db::TOOL_PREPARATION_READS);
    }
}
