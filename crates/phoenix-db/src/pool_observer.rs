//! Who owns each pool connection, and since when.
//!
//! `before_acquire` runs inside the acquiring task's poll, so the call stack at
//! that moment names the operation. No SQL, parameters or row data are recorded.

use sqlx::sqlite::SqliteConnection;
use std::backtrace::Backtrace;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Checkout {
    since: Instant,
    task: Option<String>,
    stack: Arc<Backtrace>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    /// Checked out, worker not yet answered: an unpolled acquire stays here.
    Pending(u64),
    Connection(usize),
}

#[derive(Default)]
struct State {
    next: u64,
    checkouts: HashMap<Key, Checkout>,
    window: PoolWindow,
}

/// Checkouts taken and returned since the window was last taken.
#[derive(Clone, Default)]
pub struct PoolWindow {
    pub checkouts: u64,
    pub long_checkouts: u64,
    pub longest: Duration,
    longest_stack: Option<Arc<Backtrace>>,
}

impl PoolWindow {
    pub const LONG: Duration = Duration::from_secs(1);

    /// Who held the longest checkout, if it was a long one. Slow: see
    /// [`ConnectionHolder::operation`].
    #[must_use]
    pub fn longest_operation(&self) -> Vec<String> {
        match &self.longest_stack {
            Some(stack) if self.longest >= Self::LONG => operation(stack),
            _ => Vec::new(),
        }
    }
}

#[derive(Clone, Default)]
pub struct PoolObserver {
    state: Arc<Mutex<State>>,
    longest_checkout_us: Arc<AtomicU64>,
}

/// One checked-out connection, as of the snapshot.
#[derive(Clone)]
pub struct ConnectionHolder {
    pub held_for: Duration,
    /// The worker has not answered the acquiring task yet.
    pub acquiring: bool,
    pub task: Option<String>,
    stack: Arc<Backtrace>,
}

impl ConnectionHolder {
    /// Phoenix functions on the acquiring stack, innermost first. Resolving
    /// symbols is slow: call it off the async runtime.
    #[must_use]
    pub fn operation(&self) -> Vec<String> {
        operation(&self.stack)
    }
}

fn operation(stack: &Backtrace) -> Vec<String> {
    const FRAMES: usize = 8;
    const FRAME_BYTES: usize = 160;
    stack
        .to_string()
        .lines()
        .filter_map(|line| line.trim().split_once(": ").map(|(_, name)| name))
        .filter(|name| name.starts_with("phoenix") || name.starts_with("<phoenix"))
        .filter(|name| !name.contains("PoolObserver") && !name.contains("observed_pool_options"))
        .take(FRAMES)
        .map(|name| name.chars().take(FRAME_BYTES).collect())
        .collect()
}

struct Pending {
    observer: PoolObserver,
    key: Key,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.observer.lock().checkouts.remove(&self.key);
    }
}

impl PoolObserver {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin(&self) -> Pending {
        let checkout = Checkout {
            since: Instant::now(),
            task: tokio::task::try_id().map(|id| id.to_string()),
            stack: Arc::new(Backtrace::force_capture()),
        };
        let mut state = self.lock();
        state.next += 1;
        let key = Key::Pending(state.next);
        state.checkouts.insert(key, checkout);
        Pending {
            observer: self.clone(),
            key,
        }
    }

    pub(crate) async fn checked_out(
        &self,
        connection: &mut SqliteConnection,
    ) -> Result<(), sqlx::Error> {
        let pending = self.begin();
        let id = connection_id(connection).await?;
        let mut state = self.lock();
        if let Some(checkout) = state.checkouts.get(&pending.key).cloned() {
            state.checkouts.insert(Key::Connection(id), checkout);
        }
        drop(state);
        drop(pending);
        Ok(())
    }

    pub(crate) async fn returned(
        &self,
        connection: &mut SqliteConnection,
    ) -> Result<(), sqlx::Error> {
        let id = connection_id(connection).await?;
        let mut state = self.lock();
        let Some(checkout) = state.checkouts.remove(&Key::Connection(id)) else {
            return Ok(());
        };
        let held = checkout.since.elapsed();
        state.window.checkouts += 1;
        state.window.long_checkouts += u64::from(held >= PoolWindow::LONG);
        if held > state.window.longest {
            state.window.longest = held;
            state.window.longest_stack = Some(checkout.stack);
        }
        drop(state);
        let held = u64::try_from(held.as_micros()).unwrap_or(u64::MAX);
        self.longest_checkout_us.fetch_max(held, Ordering::Relaxed);
        Ok(())
    }

    /// The window since the last call, and starts the next one.
    #[must_use]
    pub fn take_window(&self) -> PoolWindow {
        std::mem::take(&mut self.lock().window)
    }

    /// Longest completed checkout since the process started.
    #[must_use]
    pub fn longest_checkout(&self) -> Duration {
        Duration::from_micros(self.longest_checkout_us.load(Ordering::Relaxed))
    }

    /// Oldest first. A connection discarded without being returned stays listed
    /// until its address is reused, so compare with the pool's size and idle count.
    #[must_use]
    pub fn holders(&self) -> Vec<ConnectionHolder> {
        let mut checkouts: Vec<_> = self
            .lock()
            .checkouts
            .iter()
            .map(|(key, checkout)| (matches!(key, Key::Pending(_)), checkout.clone()))
            .collect();
        checkouts.sort_by_key(|(_, checkout)| checkout.since);
        checkouts
            .into_iter()
            .map(|(acquiring, checkout)| ConnectionHolder {
                held_for: checkout.since.elapsed(),
                acquiring,
                task: checkout.task,
                stack: checkout.stack,
            })
            .collect()
    }
}

/// Answered by the connection's worker, so it also proves the connection is alive.
async fn connection_id(connection: &mut SqliteConnection) -> Result<usize, sqlx::Error> {
    let mut handle = connection.lock_handle().await?;
    Ok(handle.as_raw_handle().as_ptr() as usize)
}

#[cfg(test)]
mod tests {
    use crate::Database;
    use std::future::Future as _;
    use std::time::{Duration, Instant};

    /// Opened the way production opens it: the test template builds another pool.
    async fn database() -> (tempfile::TempDir, Database) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("observed.db");
        let template = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        template.pool().close().await;
        let db = Database::open(path.to_str().unwrap()).await.unwrap();
        (directory, db)
    }

    async fn named_operation_holding_a_connection(
        db: &Database,
    ) -> sqlx::pool::PoolConnection<sqlx::Sqlite> {
        db.pool().acquire().await.unwrap()
    }

    async fn all_returned(db: &Database) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !db.pool_observer().holders().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a returned connection has no holder");
    }

    #[tokio::test]
    async fn a_full_pool_names_every_holder_without_using_a_connection() {
        let (_directory, db) = database().await;
        all_returned(&db).await;
        let limit = db.pool().options().get_max_connections() as usize;
        let mut held = Vec::new();
        for _ in 0..limit {
            held.push(named_operation_holding_a_connection(&db).await);
        }
        let holders = db.pool_observer().holders();
        assert_eq!(holders.len(), limit);
        for holder in &holders {
            assert!(!holder.acquiring);
            let operation = holder.operation();
            assert!(
                operation
                    .iter()
                    .any(|frame| frame.contains("named_operation_holding_a_connection")),
                "{operation:?}"
            );
        }
        drop(held);
        all_returned(&db).await;
        assert!(db.pool_observer().longest_checkout() > Duration::ZERO);
    }

    #[tokio::test]
    async fn an_acquire_polled_once_and_abandoned_is_visible_then_gone() {
        let (_directory, db) = database().await;
        all_returned(&db).await;
        let mut acquire = Box::pin(db.pool().acquire());
        let mut seen = false;
        let until = Instant::now() + Duration::from_secs(10);
        while !seen && Instant::now() < until {
            let polled = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(acquire.as_mut().poll(cx).is_ready())
            })
            .await;
            seen = db.pool_observer().holders().iter().any(|one| one.acquiring);
            assert!(!polled || seen, "the owner must appear before it is ready");
        }
        assert!(seen);
        drop(acquire);
        all_returned(&db).await;
    }

    #[tokio::test]
    async fn rolled_back_and_cancelled_work_leaves_no_holder() {
        let (_directory, db) = database().await;
        let tx = db.pool().begin().await.unwrap();
        drop(tx);
        let task = tokio::spawn({
            let db = db.clone();
            async move {
                let _tx = db.pool().begin().await.unwrap();
                std::future::pending::<()>().await;
            }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while db.pool_observer().holders().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        task.abort();
        all_returned(&db).await;
    }

    #[tokio::test]
    async fn a_window_names_its_longest_checkout_and_starts_empty_again() {
        let (_directory, db) = database().await;
        all_returned(&db).await;
        let _ = db.pool_observer().take_window();
        let held = named_operation_holding_a_connection(&db).await;
        // test-timing-allow: the checkout must last long enough to count as long
        tokio::time::sleep(super::PoolWindow::LONG).await;
        drop(held);
        all_returned(&db).await;
        let window = db.pool_observer().take_window();
        assert_eq!((window.checkouts, window.long_checkouts), (1, 1));
        assert!(window
            .longest_operation()
            .iter()
            .any(|frame| frame.contains("named_operation_holding_a_connection")));
        let next = db.pool_observer().take_window();
        assert_eq!((next.checkouts, next.longest), (0, Duration::ZERO));
    }

    /// Run with `--ignored --nocapture`. "stock" is the test template's pool:
    /// same settings, sqlx's own ping, no hooks.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "measurement"]
    async fn acquire_release_cost() {
        const N: usize = 5_000;
        let (_directory, hooked) = database().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("stock.db");
        let stock = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        for round in 0..6 {
            for (name, db) in [("stock ", &stock), ("hooked", &hooked)] {
                let mut samples = Vec::with_capacity(N);
                for _ in 0..N {
                    let started = Instant::now();
                    sqlx::query("SELECT 1").execute(db.pool()).await.unwrap();
                    samples.push(started.elapsed());
                }
                samples.sort();
                println!(
                    "round {round} {name}: p50 {:?} p95 {:?} p99 {:?} total {:?}",
                    samples[N / 2],
                    samples[N * 95 / 100],
                    samples[N * 99 / 100],
                    samples.iter().sum::<Duration>(),
                );
            }
        }
    }
}
