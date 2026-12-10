//! Who owns each pool connection, and since when.
//!
//! Storage is fixed: one slot per open connection, freed by that connection's own
//! `SQLite` destructor, and one per acquire the pool can admit at once. Every
//! critical section is a short scan of those arrays; nothing allocates, resolves
//! symbols or waits. Operations are static labels, so no SQL, parameter or row
//! data can be recorded.

use phoenix_time::{Duration, Instant};
use sqlx::sqlite::{SqliteConnection, SqlitePoolOptions};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The serving pool's size, which is what bounds the storage below.
pub const MAX_CONNECTIONS: usize = 10;
/// A replacement can open before the connection it replaces has finished closing.
const SLOTS: usize = 2 * MAX_CONNECTIONS;

/// Label of the watcher's own probe; not counted as work.
pub const PROBE: &str = "pool_probe";
pub const UNLABELED: &str = "unlabeled";

tokio::task_local! {
    static OPERATION: &'static str;
}

/// Names the pool checkouts made while `work` is polled. Spawned tasks do not
/// inherit it.
pub async fn operation<F: Future>(label: &'static str, work: F) -> F::Output {
    OPERATION.scope(label, work).await
}

fn current_operation() -> &'static str {
    OPERATION.try_with(|label| *label).unwrap_or(UNLABELED)
}

#[derive(Clone, Copy)]
struct Hold {
    since: Instant,
    operation: &'static str,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    /// Zero while free.
    connection: usize,
    generation: u64,
    hold: Option<Hold>,
}

/// Pool activity since the window was last taken. The probe is not counted.
#[derive(Clone, Copy, Default)]
pub struct PoolWindow {
    pub checkouts: u64,
    pub unlabeled: u64,
    pub long_checkouts: u64,
    pub longest: Duration,
    pub longest_operation: Option<&'static str>,
    /// Checkouts with no slot to record them in.
    pub untracked: u64,
}

impl PoolWindow {
    pub const LONG: Duration = Duration::from_secs(1);

    fn count(&mut self, hold: &Hold) {
        if hold.operation == PROBE {
            return;
        }
        let elapsed = hold.since.elapsed();
        self.checkouts += 1;
        self.unlabeled += u64::from(hold.operation == UNLABELED);
        self.long_checkouts += u64::from(elapsed >= Self::LONG);
        if elapsed > self.longest {
            self.longest = elapsed;
            self.longest_operation = Some(hold.operation);
        }
    }
}

#[derive(Default)]
struct State {
    generation: u64,
    slots: [Slot; SLOTS],
    acquiring: [Option<(u64, Hold)>; MAX_CONNECTIONS],
    window: PoolWindow,
    /// Since the process started: extra waits begun, and those under way now.
    settlement_retries: (u64, u64),
}

#[derive(Clone, Default)]
pub struct PoolObserver(Arc<Mutex<State>>);

/// One checked-out connection, or an acquire the worker has not answered yet.
#[derive(Clone, Copy, Debug)]
pub struct ConnectionHolder {
    pub held_for: Duration,
    pub acquiring: bool,
    pub operation: &'static str,
}

impl std::fmt::Debug for PoolObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PoolObserver")
    }
}

/// Lives in the connection's `SQLite` context, so closing the connection, however
/// that happens, frees the slot.
pub(crate) struct ConnectionSlot {
    observer: PoolObserver,
    generation: u64,
}

impl std::fmt::Debug for ConnectionSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConnectionSlot")
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        let mut state = self.observer.lock();
        let slot = state
            .slots
            .iter_mut()
            .find(|slot| slot.generation == self.generation);
        // A connection closed instead of returned still ends its checkout here.
        if let Some(hold) = slot.and_then(|slot| std::mem::take(slot).hold) {
            state.window.count(&hold);
        }
    }
}

pub(crate) struct Acquiring {
    observer: PoolObserver,
    generation: u64,
    hold: Hold,
}

impl Drop for Acquiring {
    fn drop(&mut self) {
        for entry in &mut self.observer.lock().acquiring {
            if entry.is_some_and(|(generation, _)| generation == self.generation) {
                *entry = None;
            }
        }
    }
}

impl PoolObserver {
    /// Pool options whose size is the storage bound, recording every checkout.
    ///
    /// sqlx's ping before acquire is off: asking the worker for the connection's
    /// identity proves the same liveness, and the owner is recorded before that
    /// first await.
    pub(crate) fn pool_options(&self) -> SqlitePoolOptions {
        let (acquired, released) = (self.clone(), self.clone());
        SqlitePoolOptions::new()
            .max_connections(u32::try_from(MAX_CONNECTIONS).expect("pool size fits"))
            .test_before_acquire(false)
            .before_acquire(move |connection, _| {
                let observer = acquired.clone();
                Box::pin(async move {
                    let acquiring = observer.begin();
                    let id = connection_id(connection).await?;
                    observer.checked_out(acquiring, id);
                    Ok(true)
                })
            })
            .after_release(move |connection, _| {
                let observer = released.clone();
                Box::pin(async move { observer.returned(connection).await.map(|()| true) })
            })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reserves the slot that `ConnectionSlot`'s drop frees.
    pub(crate) fn opened(&self, connection: usize) -> Option<ConnectionSlot> {
        let mut state = self.lock();
        state.generation += 1;
        let generation = state.generation;
        let slot = state.slots.iter_mut().find(|slot| slot.connection == 0)?;
        *slot = Slot {
            connection,
            generation,
            hold: None,
        };
        Some(ConnectionSlot {
            observer: self.clone(),
            generation,
        })
    }

    /// Lists the acquiring task. Call before the first await of an acquire.
    pub(crate) fn begin(&self) -> Acquiring {
        crate::settlement_acquire::connection_taken();
        let hold = Hold {
            since: Instant::now(),
            operation: current_operation(),
        };
        let mut state = self.lock();
        state.generation += 1;
        let generation = state.generation;
        if let Some(entry) = state.acquiring.iter_mut().find(|entry| entry.is_none()) {
            *entry = Some((generation, hold));
        }
        Acquiring {
            observer: self.clone(),
            generation,
            hold,
        }
    }

    /// The acquire now owns `connection`.
    pub(crate) fn checked_out(&self, acquiring: Acquiring, connection: usize) {
        let mut state = self.lock();
        let slot = state
            .slots
            .iter_mut()
            .find(|slot| slot.connection == connection);
        match slot {
            Some(slot) => slot.hold = Some(acquiring.hold),
            None => state.window.untracked += 1,
        }
        drop(state);
        drop(acquiring);
    }

    async fn returned(&self, connection: &mut SqliteConnection) -> Result<(), sqlx::Error> {
        let id = connection_id(connection).await?;
        let mut state = self.lock();
        let slot = state.slots.iter_mut().find(|slot| slot.connection == id);
        if let Some(hold) = slot.and_then(|slot| slot.hold.take()) {
            state.window.count(&hold);
        }
        Ok(())
    }

    pub(crate) fn settlement_retry_began(&self) {
        let mut state = self.lock();
        state.settlement_retries.0 += 1;
        state.settlement_retries.1 += 1;
    }

    pub(crate) fn settlement_retry_ended(&self) {
        self.lock().settlement_retries.1 -= 1;
    }

    /// Times a settlement waited again for a connection since the process started,
    /// and how many are waiting now.
    #[must_use]
    pub fn settlement_retries(&self) -> (u64, u64) {
        self.lock().settlement_retries
    }

    /// The window since the last call, and starts the next one.
    #[must_use]
    pub fn take_window(&self) -> PoolWindow {
        std::mem::take(&mut self.lock().window)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn forget_one_owner_for_test(&self) {
        let mut state = self.lock();
        if let Some(slot) = state.slots.iter_mut().find(|slot| slot.hold.is_some()) {
            slot.hold = None;
        }
    }

    /// Current owners, oldest first; at most one per slot and admitted acquire.
    #[must_use]
    pub fn holders(&self) -> Vec<ConnectionHolder> {
        let mut holders = Vec::with_capacity(SLOTS + MAX_CONNECTIONS);
        let now = Instant::now();
        let holder = |hold: &Hold, acquiring| ConnectionHolder {
            held_for: now.saturating_duration_since(hold.since),
            acquiring,
            operation: hold.operation,
        };
        let state = self.lock();
        holders.extend(
            state
                .slots
                .iter()
                .filter_map(|slot| Some(holder(slot.hold.as_ref()?, false))),
        );
        holders.extend(
            state
                .acquiring
                .iter()
                .filter_map(|entry| Some(holder(&entry.as_ref()?.1, true))),
        );
        drop(state);
        holders.sort_by_key(|holder| std::cmp::Reverse(holder.held_for));
        holders
    }
}

/// Answered by the connection's worker, so it also proves the connection is alive.
pub(crate) async fn connection_id(connection: &mut SqliteConnection) -> Result<usize, sqlx::Error> {
    let mut handle = connection.lock_handle().await?;
    Ok(handle.as_raw_handle().as_ptr() as usize)
}

#[cfg(test)]
mod tests;
