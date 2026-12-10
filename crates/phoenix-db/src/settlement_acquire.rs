//! A settlement's bounded wait for a pool connection (REQ-DWF-043).
//!
//! The retry is inside taking a connection and nowhere else: `acquire` returns
//! either a connection or an error that carries none, so whenever it waits again
//! the caller owns no connection and none of its statements has run. `BEGIN` and
//! everything after it happen once, on the connection `acquire` returned.
//!
//! A settlement waits only until it has had any connection other than one for the
//! reads before its save. The pool's own hooks see every connection the settlement
//! takes, so no write of it can come before a wait.

use crate::{Database, PoolObserver};
use sqlx::pool::PoolConnection;
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const MORE_ATTEMPTS: u32 = 2;
const EXTRA_BUDGET: Duration = Duration::from_secs(30);

struct Left {
    attempts: u32,
    budget: Duration,
    /// The settlement has had a connection it may have written on.
    issued: bool,
}

/// What one settlement may still spend, shared by all of its writes.
#[derive(Clone)]
pub struct SettlementWait {
    left: Arc<Mutex<Left>>,
    ended: CancellationToken,
}

tokio::task_local! {
    static SETTLEMENT: SettlementWait;
    /// Only reads before the save are marked, and only where they are made.
    static READS_BEFORE_THE_SAVE: ();
    /// The connection being taken is accounted for by its taker.
    static ACCOUNTED: ();
}

impl SettlementWait {
    /// `ended` is process shutdown or a closed authority fence. A user's Stop is
    /// not: ending the wait fails the settlement, which stops the process.
    #[must_use]
    pub fn new(ended: CancellationToken) -> Self {
        Self::bounded(ended, MORE_ATTEMPTS, EXTRA_BUDGET)
    }

    fn bounded(ended: CancellationToken, attempts: u32, budget: Duration) -> Self {
        Self {
            left: Arc::new(Mutex::new(Left {
                attempts,
                budget,
                issued: false,
            })),
            ended,
        }
    }

    fn next_attempt(&self) -> Option<Duration> {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        if left.issued || left.attempts == 0 || left.budget.is_zero() || self.ended.is_cancelled() {
            return None;
        }
        left.attempts -= 1;
        Some(left.budget)
    }

    fn issue(&self) {
        self.left
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .issued = true;
    }

    fn spend(&self, spent: Duration) {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        left.budget = left.budget.saturating_sub(spent);
    }
}

/// Runs a settlement whose writes may wait again for a connection. Nested
/// settlements share the outer one's budget.
pub async fn settling<F: Future>(wait: SettlementWait, settlement: F) -> F::Output {
    if SETTLEMENT.try_with(|_| ()).is_ok() {
        settlement.await
    } else {
        SETTLEMENT.scope(wait, settlement).await
    }
}

/// Reads that a settlement makes before its save, which may wait for a connection
/// as the save may. Outside a settlement this changes nothing.
pub async fn reads_before_the_save<F: Future>(reads: F) -> F::Output {
    READS_BEFORE_THE_SAVE.scope((), reads).await
}

/// Called by the pool for every connection it hands out, in the task taking it.
pub(crate) fn connection_taken() {
    if ACCOUNTED.try_with(|()| ()).is_err() {
        let _ = SETTLEMENT.try_with(SettlementWait::issue);
    }
}

struct Retrying<'a>(&'a PoolObserver);

impl Drop for Retrying<'_> {
    fn drop(&mut self) {
        self.0.settlement_retry_ended();
    }
}

/// A connection, or an error that proves none was taken.
async fn settlement_connection(
    pool: &SqlitePool,
    observer: &PoolObserver,
) -> Result<PoolConnection<Sqlite>, sqlx::Error> {
    ACCOUNTED
        .scope((), async {
            let mut outcome = pool.acquire().await;
            let Ok(wait) = SETTLEMENT.try_with(SettlementWait::clone) else {
                return outcome;
            };
            while matches!(outcome, Err(sqlx::Error::PoolTimedOut)) {
                let Some(budget) = wait.next_attempt() else {
                    break;
                };
                tracing::warn!(
                    remaining_ms = u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
                    "a settlement has no connection yet; waiting again before anything is written"
                );
                observer.settlement_retry_began();
                let retrying = Retrying(observer);
                let started = phoenix_time::timer::Instant::now();
                outcome = tokio::select! {
                    biased;
                    () = wait.ended.cancelled() => Err(sqlx::Error::PoolTimedOut),
                    acquired = phoenix_time::timer::timeout(budget, pool.acquire()) => {
                        acquired.unwrap_or(Err(sqlx::Error::PoolTimedOut))
                    }
                };
                wait.spend(started.elapsed());
                drop(retrying);
                if outcome.is_ok() {
                    tracing::warn!("a settlement got its connection after waiting again");
                }
            }
            outcome
        })
        .await
}

/// `BEGIN` for a read; waits again only as one of the reads before a save.
pub(crate) async fn begin_settlement_read(
    pool: &SqlitePool,
    observer: &PoolObserver,
) -> Result<Transaction<'static, Sqlite>, sqlx::Error> {
    if READS_BEFORE_THE_SAVE.try_with(|()| ()).is_err() || SETTLEMENT.try_with(|_| ()).is_err() {
        return pool.begin().await;
    }
    let connection = settlement_connection(pool, observer).await?;
    Transaction::begin(
        sqlx_core::pool::MaybePoolConnection::PoolConnection(connection),
        None,
    )
    .await
}

impl Database {
    /// `BEGIN IMMEDIATE` for a write that a settlement may be waiting on. Outside
    /// [`settling`] it is `pool.begin_with`.
    pub(crate) async fn begin_settlement_write(
        &self,
    ) -> Result<Transaction<'static, Sqlite>, sqlx::Error> {
        let connection = settlement_connection(&self.pool, &self.pool_observer).await?;
        let _ = SETTLEMENT.try_with(SettlementWait::issue);
        Transaction::begin(
            sqlx_core::pool::MaybePoolConnection::PoolConnection(connection),
            Some(sqlx::SqlSafeStr::into_sql_str("BEGIN IMMEDIATE")),
        )
        .await
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Database {
    /// The production pool with a shorter acquire timeout, to test waiting on it.
    ///
    /// # Panics
    /// Panics when the migrated file cannot be opened.
    pub async fn open_for_settlement_wait_test(
        path: &str,
        acquire_timeout: std::time::Duration,
    ) -> Self {
        let mut db = Self::open_migrated_for_test(path)
            .await
            .expect("migrated database");
        db.pool.close().await;
        let mut warm = Vec::new();
        db.pool = db
            .pool_observer
            .pool_options()
            .acquire_timeout(acquire_timeout)
            .connect(&format!("sqlite:{path}"))
            .await
            .expect("pool");
        for _ in 0..db.pool.options().get_max_connections() {
            warm.push(db.pool.acquire().await.expect("warm connection"));
        }
        drop(warm);
        db
    }
}

#[cfg(test)]
mod tests;
