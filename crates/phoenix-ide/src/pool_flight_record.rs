//! Bounded evidence of pool starvation and runtime stalls (REQ-DEPLOY-007e).
//!
//! One OS thread reads state that needs neither the database nor the async
//! runtime, and writes a record when something is stuck or the process stops.

use crate::db::Database;
use chrono::Utc;
use phoenix_db::ConnectionHolder;
use serde::Serialize;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const DIRECTORY: &str = "pool-flight-record";
const FILES: u64 = 8;
const MAX_RECORD_BYTES: usize = 64 * 1024;
const MAX_HOLDERS: usize = 16;
const TICK: Duration = Duration::from_millis(250);
const PROBE_EVERY: Duration = Duration::from_secs(1);
const HEALTH_EVERY: Duration = Duration::from_secs(60);
const FATAL_WRITE_BOUND: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct Thresholds {
    slow_acquire: Duration,
    stalled_runtime: Duration,
    between_records: Duration,
    health_every: Duration,
}

impl Thresholds {
    const PRODUCTION: Self = Self {
        slow_acquire: Duration::from_secs(2),
        stalled_runtime: Duration::from_secs(2),
        between_records: Duration::from_secs(60),
        health_every: HEALTH_EVERY,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Trigger {
    SlowAcquire,
    StalledRuntime,
    FatalStop,
}

#[derive(Serialize)]
struct Holder {
    held_ms: u64,
    acquiring: bool,
    task: Option<String>,
    operation: Vec<String>,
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
    /// How long the probe has waited so far. sqlx does not expose its queue.
    probe_wait_ms: Option<u64>,
    longest_checkout_ms: u64,
    runtime_silent_ms: u64,
    longest_runtime_silence_ms: u64,
    wal_bytes: Option<u64>,
    holders_omitted: usize,
    holders: Vec<Holder>,
    host: Option<Host>,
}

struct Pulse {
    started: Instant,
    /// Milliseconds after `started`; probe uses 0 for "not waiting".
    beat: AtomicU64,
    probe_since: AtomicU64,
    longest_silence: AtomicU64,
}

impl Pulse {
    fn now(&self) -> u64 {
        millis(self.started.elapsed()).max(1)
    }

    fn silence(&self) -> u64 {
        let silent = self.now().saturating_sub(self.beat.load(Ordering::Relaxed));
        self.longest_silence.fetch_max(silent, Ordering::Relaxed);
        silent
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
struct Moment {
    trigger: Trigger,
    boundary: Option<&'static str>,
    holders: Vec<ConnectionHolder>,
    pool_size: u32,
    pool_idle: usize,
    probe_wait_ms: Option<u64>,
    runtime_silent_ms: u64,
}

struct Watch {
    db: Database,
    pulse: Arc<Pulse>,
    directory: PathBuf,
    fatal: SyncSender<Moment>,
    fatal_written: std::sync::Mutex<Receiver<()>>,
}

static WATCH: OnceLock<Watch> = OnceLock::new();

impl Moment {
    fn take(
        db: &Database,
        pulse: &Pulse,
        trigger: Trigger,
        boundary: Option<&'static str>,
    ) -> Self {
        Self {
            trigger,
            boundary,
            holders: db.pool_observer().holders(),
            pool_size: db.pool().size(),
            pool_idle: db.pool().num_idle(),
            probe_wait_ms: pulse.probe_wait(),
            runtime_silent_ms: pulse.silence(),
        }
    }

    fn record(&self, db: &Database, pulse: &Pulse, directory: &Path, symbols: bool) -> Record {
        let holders = self
            .holders
            .iter()
            .take(MAX_HOLDERS)
            .map(|holder| Holder {
                held_ms: millis(holder.held_for),
                acquiring: holder.acquiring,
                task: holder.task.clone(),
                operation: if symbols {
                    holder.operation()
                } else {
                    Vec::new()
                },
            })
            .collect();
        Record {
            version: 1,
            trigger: self.trigger,
            boundary: self.boundary,
            written_at: Utc::now().to_rfc3339(),
            pid: std::process::id(),
            uptime_ms: pulse.now(),
            pool_max: db.pool().options().get_max_connections(),
            pool_size: self.pool_size,
            pool_idle: self.pool_idle,
            probe_wait_ms: self.probe_wait_ms,
            longest_checkout_ms: millis(db.pool_observer().longest_checkout()),
            runtime_silent_ms: self.runtime_silent_ms,
            longest_runtime_silence_ms: pulse.longest_silence.load(Ordering::Relaxed),
            wal_bytes: std::fs::metadata(format!("{}-wal", db.path()))
                .ok()
                .map(|metadata| metadata.len()),
            holders_omitted: self.holders.len().saturating_sub(MAX_HOLDERS),
            holders,
            // Read second: a pressured host must not delay the facts above.
            host: symbols.then(|| host(directory)),
        }
    }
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

/// Writes the facts first, then replaces them with named operations and host
/// state, so a process that dies in between still leaves the first record.
fn write(moment: &Moment, db: &Database, pulse: &Pulse, directory: &Path, slot: u64) {
    for symbols in [false, true] {
        let record = moment.record(db, pulse, directory, symbols);
        if let Err(error) = store(&record, directory, slot % FILES) {
            tracing::warn!(kind = ?error.kind(), "pool flight record not written");
            return;
        }
    }
    tracing::warn!(
        trigger = ?moment.trigger,
        boundary = moment.boundary,
        holders = moment.holders.len(),
        pool_idle = moment.pool_idle,
        probe_wait_ms = moment.probe_wait_ms,
        runtime_silent_ms = moment.runtime_silent_ms,
        "pool flight record written"
    );
}

fn store(record: &Record, directory: &Path, slot: u64) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let bytes = serde_json::to_vec(record)?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let staged = directory.join(format!("record.{slot}.tmp"));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&staged)?;
    file.write_all(&bytes)?;
    file.sync_data()?;
    std::fs::rename(&staged, directory.join(format!("record.{slot}.json")))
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

fn next_slot(directory: &Path) -> u64 {
    let newest = (0..FILES)
        .filter_map(|slot| {
            let metadata = std::fs::metadata(directory.join(format!("record.{slot}.json"))).ok()?;
            Some((metadata.modified().ok()?, slot))
        })
        .max();
    newest.map_or(0, |(_, slot)| slot + 1)
}

/// One minute of pool and runtime behavior, for trends. Fixed fields, no SQL,
/// parameters, conversations or paths.
#[derive(Default)]
struct Health {
    since: Option<Instant>,
    peak_in_use: usize,
    longest_probe_wait_ms: u64,
    slow_acquires: u64,
    longest_silence_ms: u64,
    stalls: u64,
    records: u64,
}

impl Health {
    fn sample(&mut self, db: &Database, silent: u64, probe_wait: Option<u64>) {
        self.peak_in_use = self.peak_in_use.max(in_use(db));
        self.longest_silence_ms = self.longest_silence_ms.max(silent);
        // A silent runtime cannot poll the probe, so its wait says nothing.
        if silent < millis(TICK * 2) {
            self.longest_probe_wait_ms = self.longest_probe_wait_ms.max(probe_wait.unwrap_or(0));
        }
    }

    /// Writes the line and starts the next window, once a window has passed.
    fn report_if_due(&mut self, db: &Database, pulse: &Pulse, every: Duration) {
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed() < every {
            return;
        }
        let window = db.pool_observer().take_window();
        tracing::info!(
            target: "phoenix_ide::pool_health",
            pid = std::process::id(),
            uptime_ms = pulse.now(),
            window_ms = millis(since.elapsed()),
            pool_max = db.pool().options().get_max_connections(),
            pool_size = db.pool().size(),
            in_use = in_use(db),
            peak_in_use = self.peak_in_use,
            longest_acquire_wait_ms = self.longest_probe_wait_ms,
            slow_acquires = self.slow_acquires,
            checkouts = window.checkouts,
            long_checkouts = window.long_checkouts,
            longest_checkout_ms = millis(window.longest),
            longest_checkout_operation = window.longest_operation().join(" < "),
            longest_runtime_silence_ms = self.longest_silence_ms,
            runtime_stalls = self.stalls,
            flight_records = self.records,
            "pool health"
        );
        *self = Self {
            since: Some(Instant::now()),
            ..Self::default()
        };
    }
}

fn in_use(db: &Database) -> usize {
    (db.pool().size() as usize).saturating_sub(db.pool().num_idle())
}

fn watch(
    db: &Database,
    pulse: &Pulse,
    directory: &Path,
    thresholds: Thresholds,
    fatal: &Receiver<Moment>,
    fatal_written: &SyncSender<()>,
) {
    let mut slot = next_slot(directory);
    let mut last: Option<Instant> = None;
    let mut health = Health::default();
    let mut ongoing: Option<Trigger> = None;
    loop {
        match fatal.recv_timeout(TICK) {
            Ok(moment) => {
                write(&moment, db, pulse, directory, slot);
                let _ = fatal_written.try_send(());
                return;
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let silent = pulse.silence();
        let probe_wait = pulse.probe_wait();
        health.sample(db, silent, probe_wait);
        let trigger = if silent >= millis(thresholds.stalled_runtime) {
            Some(Trigger::StalledRuntime)
        } else if silent < millis(TICK * 2)
            && probe_wait.is_some_and(|wait| wait >= millis(thresholds.slow_acquire))
        {
            // A silent runtime cannot poll the probe, so its wait says nothing.
            Some(Trigger::SlowAcquire)
        } else {
            None
        };
        // Episodes, not ticks: a long one counts once.
        if trigger != ongoing {
            health.slow_acquires += u64::from(trigger == Some(Trigger::SlowAcquire));
            health.stalls += u64::from(trigger == Some(Trigger::StalledRuntime));
            ongoing = trigger;
        }
        if let Some(trigger) = trigger {
            if last.is_none_or(|at| at.elapsed() >= thresholds.between_records) {
                last = Some(Instant::now());
                let moment = Moment::take(db, pulse, trigger, None);
                write(&moment, db, pulse, directory, slot);
                slot += 1;
                health.records += 1;
            }
        }
        health.report_if_due(db, pulse, thresholds.health_every);
    }
}

fn begin(db: &Database, data_dir: &Path, thresholds: Thresholds) -> std::io::Result<Watch> {
    let directory = prepare(data_dir)?;
    let pulse = Arc::new(Pulse {
        started: Instant::now(),
        beat: AtomicU64::new(1),
        probe_since: AtomicU64::new(0),
        longest_silence: AtomicU64::new(0),
    });
    let (fatal, fatal_moments) = sync_channel(1);
    let (written, fatal_written) = sync_channel(1);
    let thread = (db.clone(), Arc::clone(&pulse), directory.clone());
    std::thread::Builder::new()
        .name("phoenix-pool-watch".into())
        .spawn(move || {
            let (db, pulse, directory) = thread;
            watch(
                &db,
                &pulse,
                &directory,
                thresholds,
                &fatal_moments,
                &written,
            );
        })?;
    let beat = Arc::clone(&pulse);
    tokio::spawn(async move {
        loop {
            beat.beat.store(beat.now(), Ordering::Relaxed);
            tokio::time::sleep(TICK).await;
        }
    });
    let (probe, pool) = (Arc::clone(&pulse), db.pool().clone());
    tokio::spawn(async move {
        while !pool.is_closed() {
            probe.probe_since.store(probe.now(), Ordering::Relaxed);
            drop(pool.acquire().await);
            probe.probe_since.store(0, Ordering::Relaxed);
            tokio::time::sleep(PROBE_EVERY).await;
        }
    });
    Ok(Watch {
        db: db.clone(),
        pulse,
        directory,
        fatal,
        fatal_written: std::sync::Mutex::new(fatal_written),
    })
}

/// Starts watching. Failure leaves Phoenix running without flight records.
pub(crate) fn start(db: &Database, data_dir: &Path) {
    match begin(db, data_dir, Thresholds::PRODUCTION) {
        Ok(watch) => {
            let _ = WATCH.set(watch);
        }
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "pool flight record unavailable; startup continues");
        }
    }
}

impl Watch {
    fn fatal_stop(&self, boundary: &'static str) {
        let moment = Moment::take(&self.db, &self.pulse, Trigger::FatalStop, Some(boundary));
        let _ = self.fatal.try_send(moment);
    }

    fn wait_for_fatal_record(&self, bound: Duration) -> bool {
        self.fatal_written
            .lock()
            .is_ok_and(|written| written.recv_timeout(bound).is_ok())
    }
}

/// Captures the pool at the moment authority was lost. Never waits.
pub(crate) fn fatal_stop(boundary: &'static str) {
    if let Some(watch) = WATCH.get() {
        watch.fatal_stop(boundary);
    }
}

/// Bounded wait before a fatal exit for the record `fatal_stop` asked for.
pub fn finish_fatal_record() {
    if let Some(watch) = WATCH.get() {
        if !watch.wait_for_fatal_record(FATAL_WRITE_BOUND) {
            eprintln!(
                "pool flight record unfinished in {}",
                watch.directory.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUICK: Thresholds = Thresholds {
        slow_acquire: Duration::from_millis(1_500),
        stalled_runtime: Duration::from_millis(1_000),
        between_records: Duration::from_secs(60),
        health_every: Duration::from_secs(3_600),
    };
    const NEVER: Thresholds = Thresholds {
        slow_acquire: Duration::from_secs(3_600),
        stalled_runtime: Duration::from_secs(3_600),
        between_records: Duration::from_secs(3_600),
        health_every: Duration::from_secs(3_600),
    };

    /// Opened the way production opens it: the test template builds another pool.
    async fn database(directory: &Path) -> Database {
        let path = directory.join("watched.db");
        let template = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        template.pool().close().await;
        Database::open(path.to_str().unwrap()).await.unwrap()
    }

    /// Reads from a plain thread, so it works while the runtime is blocked.
    fn await_record(directory: &Path, accept: impl Fn(&serde_json::Value) -> bool) -> String {
        let path = directory.join(DIRECTORY).join("record.0.json");
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if serde_json::from_str(&text).is_ok_and(|value| accept(&value)) {
                    return text;
                }
            }
            assert!(Instant::now() < until, "no accepted record at {path:?}");
            // test-timing-allow: polls a file from outside the runtime under test
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    async fn hold_every_connection(db: &Database) -> Vec<sqlx::pool::PoolConnection<sqlx::Sqlite>> {
        let mut held = Vec::new();
        for _ in 0..db.pool().options().get_max_connections() {
            held.push(db.pool().acquire().await.unwrap());
        }
        held
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_exhausted_pool_is_recorded_with_its_holders() {
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path()).await;
        let held = hold_every_connection(&db).await;
        let _watch = begin(&db, directory.path(), QUICK).unwrap();
        let path = directory.path().to_path_buf();
        let text = tokio::task::spawn_blocking(move || {
            await_record(&path, |value| !value["host"].is_null())
        })
        .await
        .unwrap();
        let record: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(record["trigger"], "slow_acquire");
        assert_eq!(record["pool_idle"], 0);
        assert!(record["probe_wait_ms"].as_u64().unwrap() >= 1_500);
        assert!(record["wal_bytes"].is_u64());
        let holders = record["holders"].as_array().unwrap();
        assert_eq!(holders.len(), held.len());
        assert!(holders[0]["operation"]
            .to_string()
            .contains("hold_every_connection"));
    }

    #[test]
    fn a_blocked_runtime_is_recorded_while_it_is_blocked() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let text = runtime.block_on(async {
            let db = database(directory.path()).await;
            let _watch = begin(&db, directory.path(), QUICK).unwrap();
            // test-timing-allow: the heartbeat must run before the runtime is blocked
            tokio::time::sleep(Duration::from_millis(100)).await;
            // Blocks the only thread that could run async work.
            await_record(directory.path(), |_| true)
        });
        let record: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(record["trigger"], "stalled_runtime");
        assert!(record["runtime_silent_ms"].as_u64().unwrap() >= 1_000);
    }

    #[test]
    fn a_fatal_stop_is_written_with_the_pool_exhausted_and_the_runtime_blocked() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let db = database(directory.path()).await;
            let held = hold_every_connection(&db).await;
            let watch = begin(&db, directory.path(), NEVER).unwrap();
            watch.fatal_stop("test_boundary");
            // Owners let go right after the fence closes; the record must not care.
            drop(held);
            assert!(watch.wait_for_fatal_record(Duration::from_secs(20)));
        });
        let text = await_record(directory.path(), |_| true);
        let record: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(record["trigger"], "fatal_stop");
        assert_eq!(record["boundary"], "test_boundary");
        assert_eq!(record["holders"].as_array().unwrap().len(), 10);
        assert_eq!(record["pool_idle"], 0);
    }

    #[tokio::test]
    async fn records_hold_no_sql_parameter_or_path_and_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path()).await;
        let mut connection = db.pool().acquire().await.unwrap();
        let _: String = sqlx::query_scalar("SELECT ?1 AS marker_column")
            .bind("private-parameter")
            .fetch_one(&mut *connection)
            .await
            .unwrap();
        let watch = begin(&db, directory.path(), NEVER).unwrap();
        watch.fatal_stop("test_boundary");
        assert!(watch.wait_for_fatal_record(Duration::from_secs(20)));
        let text = await_record(directory.path(), |_| true);
        let record: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(record["holders"].as_array().unwrap().len(), 1);
        for forbidden in [
            "private-parameter",
            "marker_column",
            "SELECT",
            "/",
            directory.path().to_str().unwrap(),
        ] {
            assert!(!text.contains(forbidden), "{forbidden} in {text}");
        }
        let path = directory.path().join(DIRECTORY).join("record.0.json");
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[derive(Clone, Default)]
    struct Lines(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn health_line_reports_one_window_and_starts_the_next_empty() {
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path()).await;
        let pulse = Pulse {
            started: Instant::now(),
            beat: AtomicU64::new(1),
            probe_since: AtomicU64::new(0),
            longest_silence: AtomicU64::new(0),
        };
        let held = hold_every_connection(&db).await;
        let mut health = Health::default();
        health.sample(&db, 0, Some(1_700));
        health.sample(&db, 2_500, Some(9_000));
        health.slow_acquires = 1;
        health.stalls = 1;
        drop(held);
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            health.report_if_due(&db, &pulse, Duration::ZERO);
            health.report_if_due(&db, &pulse, Duration::from_secs(3_600));
        });
        let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        let line: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(line["target"], "phoenix_ide::pool_health");
        let fields = &line["fields"];
        assert_eq!(fields["pool_max"], 10);
        assert_eq!(fields["peak_in_use"], 10);
        // The wait seen while the runtime was silent is not an acquire wait.
        assert_eq!(fields["longest_acquire_wait_ms"], 1_700);
        assert_eq!(fields["longest_runtime_silence_ms"], 2_500);
        assert_eq!(fields["slow_acquires"], 1);
        assert_eq!(fields["runtime_stalls"], 1);
        assert_eq!(
            (health.peak_in_use, health.slow_acquires, health.stalls),
            (0, 0, 0)
        );
    }

    #[test]
    fn slots_rotate_within_the_bound_and_continue_after_the_newest() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(next_slot(directory.path()), 0);
        std::fs::write(directory.path().join("record.5.json"), b"{}").unwrap();
        assert_eq!(next_slot(directory.path()), 6);
        assert_eq!(8 % FILES, 0);
    }
}
