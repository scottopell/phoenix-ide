use super::*;

thread_local! {
    pub(crate) static FATAL_STOPS: std::cell::RefCell<Vec<&'static str>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

const QUICK: Thresholds = Thresholds {
    slow_acquire: Duration::from_millis(1_500),
    stalled_runtime: Duration::from_millis(1_000),
    between_records: Duration::from_secs(60),
    health_every: Duration::from_secs(3_600),
};
/// A slow machine cannot turn this one into a stall.
const ONLY_SLOW_ACQUIRES: Thresholds = Thresholds {
    stalled_runtime: Duration::from_secs(3_600),
    ..QUICK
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
fn await_file(directory: &Path, name: &str) -> String {
    let path = directory.join(DIRECTORY).join(name);
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(text) = std::fs::read_to_string(&path) {
            return text;
        }
        assert!(Instant::now() < until, "no record at {path:?}");
        // test-timing-allow: polls a file from outside the runtime under test
        phoenix_time::sleep_blocking(Duration::from_millis(50));
    }
}

fn parse(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap()
}

async fn hold_every_connection(db: &Database) -> Vec<sqlx::pool::PoolConnection<sqlx::Sqlite>> {
    let mut held = Vec::new();
    for _ in 0..db.pool().options().get_max_connections() {
        held.push(
            phoenix_db::operation("test_holder", db.pool().acquire())
                .await
                .unwrap(),
        );
    }
    held
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exhausted_pool_is_recorded_with_its_holders() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let held = hold_every_connection(&db).await;
    let _watch = begin(&db, directory.path(), ONLY_SLOW_ACQUIRES).unwrap();
    let path = directory.path().to_path_buf();
    let text = tokio::task::spawn_blocking(move || await_file(&path, "record.0.json"))
        .await
        .unwrap();
    let record = parse(&text);
    assert_eq!(record["trigger"], "slow_acquire");
    assert_eq!(record["pool_idle"], 0);
    assert_eq!(record["unlisted"], 0);
    assert!(record["probe_wait_ms"].as_u64().unwrap() >= 1_500);
    assert!(record["wal_bytes"].is_u64() && record["host"].is_object());
    let holders = record["holders"].as_array().unwrap();
    assert_eq!(holders.len(), held.len());
    assert!(holders.iter().all(|one| one["operation"] == "test_holder"));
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
        phoenix_time::timer::sleep(Duration::from_millis(100)).await;
        // Blocks the only thread that could run async work.
        await_file(directory.path(), "record.0.json")
    });
    assert_eq!(parse(&text)["trigger"], "stalled_runtime");
}

/// The watcher is stuck: its staging file is a pipe nobody reads, so opening it
/// blocks that thread. The fatal record must be written all the same.
#[test]
fn a_fatal_stop_is_written_while_the_watcher_is_stuck_and_the_runtime_blocked() {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    let pipe = prepare(directory.path()).unwrap().join("record.0.tmp");
    let raw = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
    // SAFETY: `raw` is a nul-terminated path.
    assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let db = database(directory.path()).await;
        let held = hold_every_connection(&db).await;
        let watch = begin(&db, directory.path(), QUICK).unwrap();
        // Long enough for the watcher to start the write that never returns.
        // test-timing-allow: blocking the runtime past its threshold is the trigger
        phoenix_time::sleep_blocking(QUICK.stalled_runtime * 2);
        watch.fatal_stop("test_boundary");
        // Owners let go right after the fence closes; the record must not care.
        drop(held);
        assert!(watch.wait_for_fatal_record(Duration::from_secs(20)));
    });
    let record = parse(&await_file(directory.path(), "fatal.0.json"));
    assert_eq!(record["trigger"], "fatal_stop");
    assert_eq!(record["boundary"], "test_boundary");
    assert_eq!(record["holders"].as_array().unwrap().len(), 10);
    assert_eq!(record["pool_idle"], 0);
    assert!(!pipe.with_file_name("record.0.json").exists());
    // Lets the watcher's open return, so its thread can end.
    drop(
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&pipe),
    );
}

#[tokio::test]
async fn records_hold_only_labels_and_numbers_and_are_private() {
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
    let text = await_file(directory.path(), "fatal.0.json");
    let holders = parse(&text)["holders"].as_array().unwrap().len();
    assert!(holders >= 1);
    for forbidden in ["private-parameter", "marker_column", "SELECT", "/"] {
        assert!(!text.contains(forbidden), "{forbidden} in {text}");
    }
    let path = directory.path().join(DIRECTORY).join("fatal.0.json");
    let mode = std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn a_connection_out_of_the_pool_without_an_owner_is_unlisted() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let held = hold_every_connection(&db).await;
    let listed = db.pool_observer().holders().len();
    db.pool_observer().forget_one_owner_for_test();
    let record = record(&db, &Pulse::new(), Trigger::SlowAcquire, None);
    assert_eq!(record.holders.len(), listed - 1);
    assert_eq!(record.unlisted, 1);
    drop(held);
}

#[tokio::test]
async fn files_rotate_within_the_bound_continue_after_restart_and_leave_no_staging() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let target = prepare(directory.path()).unwrap();
    let pulse = Pulse::new();
    let mut files = Files::new(&target, "record");
    for _ in 0..FILES + 3 {
        files
            .write(&record(&db, &pulse, Trigger::SlowAcquire, None))
            .unwrap();
    }
    let mut names: Vec<_> = std::fs::read_dir(&target)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    let expected: Vec<_> = (0..FILES)
        .map(|slot| format!("record.{slot}.json"))
        .collect();
    assert_eq!(names, expected);
    assert_eq!(Files::new(&target, "record").next % FILES, 3);
}

/// The first file is from before the clock was set back, so every later write has
/// the same or an earlier time by the clock.
#[tokio::test]
async fn a_restart_continues_after_the_newest_file_whatever_the_clock_did() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let target = prepare(directory.path()).unwrap();
    let pulse = Pulse::new();
    let write = |files: &mut Files| {
        files
            .write(&record(&db, &pulse, Trigger::SlowAcquire, None))
            .unwrap();
    };
    write(&mut Files::new(&target, "record"));
    std::fs::File::options()
        .write(true)
        .open(target.join("record.0.json"))
        .unwrap()
        .set_modified(phoenix_time::SystemTime::now() + Duration::from_secs(3_600))
        .unwrap();
    for written in 1..FILES * 2 + 3 {
        let mut files = Files::new(&target, "record");
        assert_eq!(files.next % FILES, written % FILES);
        write(&mut files);
    }
    let mut files = Files::new(&target, "record");
    for _ in 0..FILES + 2 {
        write(&mut files);
    }
    assert_eq!(
        Files::new(&target, "record").next % FILES,
        files.next % FILES
    );
}

/// A clean exit must be able to close the database: nothing may keep it.
#[tokio::test]
async fn a_dropped_watch_lets_go_of_the_database() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let watch = begin(&db, directory.path(), NEVER).unwrap();
    let pulse = Arc::downgrade(&watch.pulse);
    db.pool().close().await;
    drop(watch);
    phoenix_time::timer::timeout(Duration::from_secs(10), async {
        // The heartbeat task is the only owner that may remain.
        while pulse.strong_count() > 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the watcher threads and the probe end with the watch");
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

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
async fn the_health_line_names_a_connection_that_is_still_held() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let _held = hold_every_connection(&db).await;
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    let window = policy::Window {
        peak_in_use: 10,
        slow_acquires: 1,
        ..Default::default()
    };
    tracing::subscriber::with_default(subscriber, || {
        report(
            &db,
            &Pulse::new(),
            &window,
            &db.pool_observer().take_window(),
        );
    });
    let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    let line = parse(&text);
    assert_eq!(line["target"], "phoenix_ide::pool_health");
    let fields = &line["fields"];
    assert_eq!(fields["in_use"], 10);
    assert_eq!(fields["peak_in_use"], 10);
    assert_eq!(fields["slow_acquires"], 1);
    assert_eq!(fields["current_longest_hold_operation"], "test_holder");
}
