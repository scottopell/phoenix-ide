//! Bounded evidence of pool starvation and runtime stalls (REQ-DEPLOY-007e).
//!
//! Two OS threads, neither needing the database nor the async runtime: one
//! watches and reports, the other only writes the fatal record.

use crate::db::Database;
use phoenix_db::{ConnectionHolder, PoolWindow, PROBE};
use phoenix_time::{Duration, Instant, SystemTime};
use serde::Serialize;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};

mod policy;
use policy::{Policy, Thresholds, Trigger};

pub(crate) const DIRECTORY: &str = "pool-flight-record";
const FILES: u64 = 8;
const TICK: Duration = Duration::from_millis(250);
const PROBE_EVERY: Duration = Duration::from_secs(1);
const HEALTH_EVERY: Duration = Duration::from_secs(60);
/// More than any file system rounds a modification time by.
const STEP: Duration = Duration::from_secs(2);
const FATAL_WRITE_BOUND: Duration = Duration::from_secs(2);

#[derive(Serialize)]
struct Holder {
    held_ms: u64,
    acquiring: bool,
    operation: &'static str,
}

#[derive(Serialize)]
struct Host {
    load_one: f64,
    available_memory_bytes: u64,
    swap_used_bytes: u64,
    disk_available_bytes: Option<u64>,
}

#[derive(Serialize)]
struct Record {
    version: u8,
    trigger: Trigger,
    boundary: Option<&'static str>,
    written_at: String,
    pid: u32,
    uptime_ms: u64,
    pool_max: u32,
    pool_size: u32,
    pool_idle: usize,
    /// Roughly the connections out of the pool that `holders` does not list, such as
    /// one still opening. The two counts are read apart, so one value means little.
    unlisted: usize,
    /// How long the probe has waited so far. sqlx does not expose its queue.
    probe_wait_ms: Option<u64>,
    runtime_silent_ms: u64,
    /// Since the process started.
    settlement_retries_total: u64,
    settlements_waiting: u64,
    holders: Vec<Holder>,
    wal_bytes: Option<u64>,
    host: Option<Host>,
}

struct Pulse {
    started: Instant,
    /// Milliseconds after `started`; the probe uses 0 for "not waiting".
    beat: AtomicU64,
    probe_since: AtomicU64,
}

impl Pulse {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            beat: AtomicU64::new(1),
            probe_since: AtomicU64::new(0),
        }
    }

    fn now(&self) -> u64 {
        millis(self.started.elapsed()).max(1)
    }

    fn silence(&self) -> u64 {
        self.now().saturating_sub(self.beat.load(Ordering::Relaxed))
    }

    fn probe_wait(&self) -> Option<u64> {
        match self.probe_since.load(Ordering::Relaxed) {
            0 => None,
            since => Some(self.now().saturating_sub(since)),
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Taken at the trigger, before the stuck owners can let go.
fn record(
    db: &Database,
    pulse: &Pulse,
    trigger: Trigger,
    boundary: Option<&'static str>,
) -> Record {
    let holders: Vec<_> = db.pool_observer().holders().iter().map(holder).collect();
    let (settlement_retries_total, settlements_waiting) = db.pool_observer().settlement_retries();
    Record {
        version: 1,
        trigger,
        boundary,
        written_at: phoenix_time::utc_now().to_rfc3339(),
        pid: std::process::id(),
        uptime_ms: pulse.now(),
        pool_max: db.pool().options().get_max_connections(),
        pool_size: db.pool().size(),
        pool_idle: db.pool().num_idle(),
        unlisted: in_use(db).saturating_sub(holders.len()),
        probe_wait_ms: pulse.probe_wait(),
        runtime_silent_ms: pulse.silence(),
        settlement_retries_total,
        settlements_waiting,
        holders,
        wal_bytes: None,
        host: None,
    }
}

fn holder(holder: &ConnectionHolder) -> Holder {
    Holder {
        held_ms: millis(holder.held_for),
        acquiring: holder.acquiring,
        operation: holder.operation,
    }
}

fn wal_bytes(db: &Database) -> Option<u64> {
    let wal = std::fs::metadata(format!("{}-wal", db.path())).ok()?;
    Some(wal.len())
}

fn host(directory: &Path) -> Host {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    Host {
        load_one: sysinfo::System::load_average().one,
        available_memory_bytes: system.available_memory(),
        swap_used_bytes: system.used_swap(),
        disk_available_bytes: fs_available(directory),
    }
}

#[allow(clippy::unnecessary_cast, clippy::cast_lossless)]
fn fs_available(directory: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(directory.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is nul-terminated and `stat` is written before it is read.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    Some(stat.f_bavail as u64 * stat.f_frsize as u64)
}

/// Rotating private files under one name. Replacement is atomic. Each file's
/// modification time is later than that of every file written before it, whatever
/// the clock does, so a restart can tell which is newest.
struct Files {
    directory: PathBuf,
    name: &'static str,
    next: u64,
    newest: Option<SystemTime>,
}

impl Files {
    fn new(directory: &Path, name: &'static str) -> Self {
        let newest = (0..FILES)
            .filter_map(|slot| {
                let path = directory.join(format!("{name}.{slot}.json"));
                Some((std::fs::metadata(path).ok()?.modified().ok()?, slot))
            })
            .max();
        Self {
            directory: directory.to_path_buf(),
            name,
            next: newest.map_or(0, |(_, slot)| slot + 1),
            newest: newest.map(|(modified, _)| modified),
        }
    }

    fn write(&mut self, record: &Record) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let slot = self.next % FILES;
        let staged = self.directory.join(format!("{}.{slot}.tmp", self.name));
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&staged)?;
        file.write_all(&serde_json::to_vec(record)?)?;
        let now = SystemTime::now();
        let after = self.newest.and_then(|newest| newest.checked_add(STEP));
        let modified = after.map_or(now, |after| after.max(now));
        // A record in the wrong place is worth more than none.
        if let Err(error) = file.set_modified(modified) {
            tracing::debug!(kind = ?error.kind(), "flight record keeps the clock's time");
        }
        file.sync_all()?;
        let path = self.directory.join(format!("{}.{slot}.json", self.name));
        std::fs::rename(&staged, path)?;
        self.next += 1;
        self.newest = Some(modified);
        Ok(())
    }
}

fn prepare(data_dir: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt as _;
    let directory = data_dir.join(DIRECTORY);
    match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    if std::fs::symlink_metadata(&directory)?.is_dir() {
        Ok(directory)
    } else {
        Err(std::io::ErrorKind::InvalidData.into())
    }
}

/// One minute of pool and runtime behavior, for trends. Fixed fields and static
/// labels only.
fn report(db: &Database, pulse: &Pulse, policy: &policy::Window, window: &PoolWindow) {
    let holders = db.pool_observer().holders();
    let (settlement_retries_total, settlements_waiting) = db.pool_observer().settlement_retries();
    let oldest = holders.iter().find(|holder| holder.operation != PROBE);
    tracing::info!(
        target: "phoenix_ide::pool_health",
        pid = std::process::id(),
        uptime_ms = pulse.now(),
        pool_max = db.pool().options().get_max_connections(),
        pool_size = db.pool().size(),
        in_use = in_use(db),
        unlisted = in_use(db).saturating_sub(holders.len()),
        peak_in_use = policy.peak_in_use,
        longest_acquire_wait_ms = policy.longest_probe_wait_ms,
        slow_acquires = policy.slow_acquires,
        longest_runtime_silence_ms = policy.longest_silence_ms,
        runtime_stalls = policy.stalls,
        settlement_retries_total,
        settlements_waiting,
        checkouts = window.checkouts,
        unlabeled_checkouts = window.unlabeled,
        untracked_checkouts = window.untracked,
        long_checkouts = window.long_checkouts,
        longest_checkout_ms = millis(window.longest),
        longest_checkout_operation = window.longest_operation.unwrap_or("none"),
        current_longest_hold_ms = oldest.map_or(0, |holder| millis(holder.held_for)),
        current_longest_hold_operation = oldest.map_or("none", |holder| holder.operation),
        "pool health"
    );
}

fn in_use(db: &Database) -> usize {
    (db.pool().size() as usize).saturating_sub(db.pool().num_idle())
}

fn watch(
    db: &Database,
    pulse: &Pulse,
    directory: &Path,
    thresholds: Thresholds,
    stop: &Receiver<()>,
) {
    let mut files = Files::new(directory, "record");
    let mut policy = Policy::new(thresholds);
    while matches!(stop.recv_timeout(TICK), Err(RecvTimeoutError::Timeout)) {
        let now = pulse.started.elapsed();
        if let Some(trigger) = policy.step(now, pulse.silence(), pulse.probe_wait(), in_use(db)) {
            let mut record = record(db, pulse, trigger, None);
            record.wal_bytes = wal_bytes(db);
            record.host = Some(host(directory));
            match files.write(&record) {
                Ok(()) => tracing::warn!(?trigger, "pool flight record written"),
                Err(error) => {
                    tracing::warn!(kind = ?error.kind(), "pool flight record not written");
                }
            }
        }
        if let Some(window) = policy.take_window(now) {
            report(db, pulse, &window, &db.pool_observer().take_window());
            crate::run_marker::touch();
        }
    }
}

struct Watch {
    db: Database,
    pulse: Arc<Pulse>,
    fatal: SyncSender<Record>,
    fatal_written: Receiver<()>,
    _stop: SyncSender<()>,
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);

fn begin(db: &Database, data_dir: &Path, thresholds: Thresholds) -> std::io::Result<Watch> {
    let directory = prepare(data_dir)?;
    let pulse = Arc::new(Pulse::new());
    let (fatal, fatal_records) = sync_channel::<Record>(1);
    let (written, fatal_written) = sync_channel(1);
    let mut files = Files::new(&directory, "fatal");
    std::thread::Builder::new()
        .name("phoenix-pool-fatal".into())
        .spawn(move || {
            if let Ok(record) = fatal_records.recv() {
                if files.write(&record).is_ok() {
                    let _ = written.try_send(());
                }
            }
        })?;
    let (stop, stopped) = sync_channel(0);
    let thread = (db.clone(), Arc::clone(&pulse));
    std::thread::Builder::new()
        .name("phoenix-pool-watch".into())
        .spawn(move || watch(&thread.0, &thread.1, &directory, thresholds, &stopped))?;
    let beat = Arc::clone(&pulse);
    tokio::spawn(async move {
        loop {
            beat.beat.store(beat.now(), Ordering::Relaxed);
            phoenix_time::timer::sleep(TICK).await;
        }
    });
    let (probe, pool) = (Arc::clone(&pulse), db.pool().clone());
    tokio::spawn(phoenix_db::operation(PROBE, async move {
        while !pool.is_closed() {
            probe.probe_since.store(probe.now(), Ordering::Relaxed);
            drop(pool.acquire().await);
            probe.probe_since.store(0, Ordering::Relaxed);
            phoenix_time::timer::sleep(PROBE_EVERY).await;
        }
    }));
    Ok(Watch {
        db: db.clone(),
        pulse,
        fatal,
        fatal_written,
        _stop: stop,
    })
}

/// Starts watching. Failure leaves Phoenix running without flight records.
pub(crate) fn start(db: &Database, data_dir: &Path) {
    match begin(db, data_dir, Thresholds::PRODUCTION) {
        Ok(watch) => {
            *WATCH
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(watch);
        }
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "pool flight record unavailable; startup continues");
        }
    }
}

/// Lets go of the database, so a clean exit can close it as if nothing watched.
pub(crate) fn stop() {
    drop(
        WATCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take(),
    );
}

impl Watch {
    fn fatal_stop(&self, boundary: &'static str) {
        let record = record(&self.db, &self.pulse, Trigger::FatalStop, Some(boundary));
        let _ = self.fatal.try_send(record);
    }

    fn wait_for_fatal_record(&self, bound: Duration) -> bool {
        self.fatal_written.recv_timeout(bound).is_ok()
    }
}

/// Captures the pool at the moment authority was lost. Never waits.
pub(crate) fn fatal_stop(boundary: &'static str) {
    #[cfg(test)]
    tests::FATAL_STOPS.with_borrow_mut(|stops| stops.push(boundary));
    if let Ok(watch) = WATCH.try_lock() {
        if let Some(watch) = watch.as_ref() {
            watch.fatal_stop(boundary);
        }
    }
}

/// Bounded wait before a fatal exit for the record `fatal_stop` asked for.
pub fn finish_fatal_record() {
    if let Ok(watch) = WATCH.try_lock() {
        if let Some(watch) = watch.as_ref() {
            watch.wait_for_fatal_record(FATAL_WRITE_BOUND);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
