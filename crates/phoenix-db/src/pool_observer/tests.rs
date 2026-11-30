use super::{operation, PoolObserver, PoolWindow, MAX_CONNECTIONS, PROBE, SLOTS, UNLABELED};
use crate::Database;
use std::future::Future as _;
use std::time::{Duration, Instant};

const BOUND: Duration = Duration::from_secs(10);

/// Opened the way production opens it: the test template builds another pool.
async fn database() -> (tempfile::TempDir, Database) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("observed.db");
    let template = Database::open_migrated_for_test(path.to_str().unwrap())
        .await
        .unwrap();
    template.pool().close().await;
    let db = Database::open(path.to_str().unwrap()).await.unwrap();
    nothing_held(db.pool_observer()).await;
    let _ = db.pool_observer().take_window();
    (directory, db)
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(BOUND, async {
        while !done() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

async fn nothing_held(observer: &PoolObserver) {
    until("a returned or closed connection has no holder", || {
        observer.holders().is_empty()
    })
    .await;
}

fn open_slots(observer: &PoolObserver) -> usize {
    let state = observer.lock();
    state
        .slots
        .iter()
        .filter(|slot| slot.connection != 0)
        .count()
}

#[tokio::test]
async fn a_full_pool_names_every_holder_without_using_a_connection() {
    let (_directory, db) = database().await;
    assert_eq!(
        db.pool().options().get_max_connections() as usize,
        MAX_CONNECTIONS
    );
    let mut held = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        held.push(operation("full_pool", db.pool().acquire()).await.unwrap());
    }
    let holders = db.pool_observer().holders();
    assert_eq!(holders.len(), MAX_CONNECTIONS);
    assert!(holders
        .iter()
        .all(|holder| holder.operation == "full_pool" && !holder.acquiring));
    drop(held);
    nothing_held(db.pool_observer()).await;
}

#[tokio::test]
async fn an_acquire_polled_once_and_abandoned_is_visible_then_gone() {
    let (_directory, db) = database().await;
    let mut acquire = Box::pin(operation("abandoned", db.pool().acquire()));
    let until = Instant::now() + BOUND;
    let mut seen = false;
    while !seen && Instant::now() < until {
        let ready =
            std::future::poll_fn(|cx| std::task::Poll::Ready(acquire.as_mut().poll(cx).is_ready()))
                .await;
        seen = db
            .pool_observer()
            .holders()
            .iter()
            .any(|holder| holder.acquiring && holder.operation == "abandoned");
        assert!(!ready || seen, "the owner must appear before it is ready");
    }
    assert!(seen);
    drop(acquire);
    nothing_held(db.pool_observer()).await;
    assert!(db
        .pool_observer()
        .lock()
        .acquiring
        .iter()
        .all(Option::is_none));
}

#[tokio::test]
async fn closed_expired_and_cancelled_connections_free_their_slots() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("expiring.db");
    let template = Database::open_migrated_for_test(path.to_str().unwrap())
        .await
        .unwrap();
    template.pool().close().await;
    let observer = PoolObserver::default();
    let options = || {
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .foreign_keys(true)
    };
    // Every return is past its lifetime, so sqlx closes it without `after_release`.
    let expiring = crate::observe_connections(
        observer.pool_options(),
        &observer,
        crate::SqliteWorkloadCollector::new(),
    )
    .max_lifetime(Duration::ZERO)
    .connect_with(options())
    .await
    .unwrap();
    for _ in 0..4 * SLOTS {
        drop(expiring.acquire().await.unwrap());
    }
    nothing_held(&observer).await;
    until("expired connections free their slots", || {
        open_slots(&observer) <= MAX_CONNECTIONS
    })
    .await;
    expiring.close().await;
    until("a closed pool keeps no slot", || open_slots(&observer) == 0).await;

    let pool = crate::observe_connections(
        observer.pool_options(),
        &observer,
        crate::SqliteWorkloadCollector::new(),
    )
    .connect_with(options())
    .await
    .unwrap();
    for _ in 0..2 * SLOTS {
        let mut connection = pool.acquire().await.unwrap();
        connection.close_on_drop();
    }
    nothing_held(&observer).await;
    for _ in 0..2 * SLOTS {
        let mut connection = pool.acquire().await.unwrap();
        // The returning task is polled once and dropped mid-return.
        let mut returning = Box::pin(connection.return_to_pool());
        let _ = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(returning.as_mut().poll(cx).is_ready())
        })
        .await;
        drop(returning);
    }
    nothing_held(&observer).await;
    assert_eq!(observer.take_window().untracked, 0);
}

#[tokio::test]
async fn closing_one_connection_leaves_the_older_and_newer_owners_listed() {
    let (_directory, db) = database().await;
    let older = operation("older", db.pool().acquire()).await.unwrap();
    let mut closing = operation("closing", db.pool().acquire()).await.unwrap();
    let newer = operation("newer", db.pool().acquire()).await.unwrap();
    closing.close_on_drop();
    drop(closing);
    until("only the closed connection's slot is freed", || {
        open_slots(db.pool_observer()) == 2
    })
    .await;
    let mut owners: Vec<_> = db
        .pool_observer()
        .holders()
        .iter()
        .map(|holder| holder.operation)
        .collect();
    owners.sort_unstable();
    assert_eq!(owners, ["newer", "older"]);
    drop((older, newer));
}

#[tokio::test]
async fn aborted_work_leaves_no_holder() {
    let (_directory, db) = database().await;
    let source = db.clone();
    let task = tokio::spawn(operation("aborted", async move {
        let _tx = source.pool().begin().await.unwrap();
        std::future::pending::<()>().await;
    }));
    until("the transaction is held", || {
        db.pool_observer()
            .holders()
            .iter()
            .any(|holder| holder.operation == "aborted" && !holder.acquiring)
    })
    .await;
    task.abort();
    nothing_held(db.pool_observer()).await;
}

#[tokio::test]
async fn a_window_counts_work_but_not_the_probe_and_starts_empty_again() {
    let (_directory, db) = database().await;
    drop(operation(PROBE, db.pool().acquire()).await.unwrap());
    nothing_held(db.pool_observer()).await;
    drop(db.pool().acquire().await.unwrap());
    nothing_held(db.pool_observer()).await;
    let held = operation("slow_work", db.pool().acquire()).await.unwrap();
    // test-timing-allow: the checkout must last long enough to count as long
    tokio::time::sleep(PoolWindow::LONG).await;
    drop(held);
    nothing_held(db.pool_observer()).await;
    let window = db.pool_observer().take_window();
    assert_eq!(
        (window.checkouts, window.unlabeled, window.long_checkouts),
        (2, 1, 1)
    );
    assert_eq!(window.longest_operation, Some("slow_work"));
    assert_eq!(db.pool_observer().take_window().checkouts, 0);
}

#[tokio::test]
async fn unlabeled_work_is_visible_as_unlabeled() {
    let (_directory, db) = database().await;
    let held = db.pool().acquire().await.unwrap();
    assert_eq!(db.pool_observer().holders()[0].operation, UNLABELED);
    drop(held);
}

/// Run with `--ignored --nocapture`. "stock" is the test template's pool: same
/// settings, sqlx's own ping, no hooks.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "measurement"]
async fn acquire_release_cost() {
    const PER_TASK: usize = 1_000;
    let (_directory, hooked) = database().await;
    let directory = tempfile::tempdir().unwrap();
    let stock = Database::open_migrated_for_test(directory.path().join("s.db").to_str().unwrap())
        .await
        .unwrap();
    for tasks in [1_usize, 8, 32] {
        for round in 0..4 {
            for (name, db) in [("stock ", &stock), ("hooked", &hooked)] {
                let started = Instant::now();
                let work: Vec<_> = (0..tasks)
                    .map(|_| {
                        let db = db.clone();
                        tokio::spawn(operation("bench", async move {
                            let mut samples = Vec::with_capacity(PER_TASK);
                            for _ in 0..PER_TASK {
                                let started = Instant::now();
                                drop(db.pool().acquire().await.unwrap());
                                samples.push(started.elapsed());
                            }
                            samples
                        }))
                    })
                    .collect();
                let mut samples = Vec::new();
                for task in work {
                    samples.extend(task.await.unwrap());
                }
                let wall = started.elapsed();
                samples.sort();
                println!(
                    "tasks {tasks:2} round {round} {name}: p50 {:?} p99 {:?} max {:?} wall {wall:?}",
                    samples[samples.len() / 2],
                    samples[samples.len() * 99 / 100],
                    samples[samples.len() - 1],
                );
            }
        }
    }
}
