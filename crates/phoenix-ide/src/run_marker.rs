//! Whether the previous run of this server ended cleanly (REQ-DEPLOY-006C).
//!
//! One file in the data directory holds the running server's identity and is
//! emptied when a shutdown finishes. Text found at startup is a run that did not.
//! Its first byte says whether a stop had been requested. The file's lock tells a
//! run that ended from a server that is still running. An error here changes
//! neither a startup nor a shutdown; a file system that does not answer holds
//! both, as it does for every other file they use.

use chrono::{DateTime, Utc};
use phoenix_time::SystemTime;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::io::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

const NAME: &str = "run-marker.json";
const MAX_BYTES: u64 = 4 * 1024;
const MAX_EVIDENCE: usize = 8;
const RUNNING: u8 = b'R';
const STOPPING: u8 = b'S';
/// It failed: a panic, an abort or a fatal exit, which a stop request does not soften.
const FAILED: u8 = b'F';

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Marker {
    pid: u32,
    version: String,
    git_sha: String,
    /// `None` when the host does not say, which is not a different boot.
    boot: Option<String>,
    started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum HostRestart {
    Restarted,
    NotRestarted,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct UnfinishedRunIdentity {
    pub pid: u32,
    pub version: String,
    pub git_sha: String,
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum UnfinishedRunEnd {
    /// Nothing asked it to stop.
    Unclean,
    /// It was asked to stop and ended before its shutdown finished.
    RequestedStopUnfinished,
}

/// The run before this one did not finish a shutdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct UnfinishedPreviousRun {
    pub end: UnfinishedRunEnd,
    /// `None` when the marker could not be understood.
    pub run: Option<UnfinishedRunIdentity>,
    /// Refreshed about once a minute while the health thread runs.
    pub last_sign_of_life: Option<DateTime<Utc>>,
    pub host_restart: HostRestart,
    /// Diagnostics dated between that run's start and this one.
    pub evidence_paths: Vec<String>,
}

static MARKER: Mutex<Option<File>> = Mutex::new(None);
static PREVIOUS: OnceLock<UnfinishedPreviousRun> = OnceLock::new();
/// The marker, for the signal handler. Its file is never closed.
static DESCRIPTOR: AtomicI32 = AtomicI32::new(-1);
/// The marker's state: running, then stopping, or failed, which is final.
static STATE: AtomicU8 = AtomicU8::new(RUNNING);
/// The process that owns the marker. A forked child inherits the handlers and the
/// descriptor, and must not write to it.
static OWNER: AtomicI32 = AtomicI32::new(-1);
/// Whether stop signals now run the shutdown that clears the marker.
static AWAITED: AtomicBool = AtomicBool::new(false);

pub(crate) fn previous() -> Option<UnfinishedPreviousRun> {
    PREVIOUS.get().cloned()
}

/// Reports how the previous run ended and marks this one as running.
pub(crate) fn begin(data_dir: &Path, fatal_log: Option<&Path>, started_at: DateTime<Utc>) {
    let marker = Marker {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        git_sha: env!("PHOENIX_GIT_SHA").to_owned(),
        boot: phoenix_browser::boot_identity(),
        started_at,
    };
    let mut file = match open(data_dir) {
        Ok(file) => file,
        Err(error) => return unavailable(&error),
    };
    // Reported first: what the previous run left must not depend on a write.
    match take_previous(&mut file, data_dir, fatal_log, &marker) {
        Ok(Some(previous)) => {
            report(&previous);
            let _ = PREVIOUS.set(previous);
        }
        Ok(None) => {}
        Err(error) => return unavailable(&error),
    }
    // Before the marker is written, so that a stop never leaves it behind.
    // SAFETY: getpid has no preconditions.
    OWNER.store(unsafe { libc::getpid() }, Ordering::SeqCst);
    DESCRIPTOR.store(file.as_raw_fd(), Ordering::SeqCst);
    catch_stop_signals();
    if let Err(error) = write(&mut file, &marker) {
        DESCRIPTOR.store(-1, Ordering::SeqCst);
        unavailable(&error);
        // A handler may be using the descriptor: it must not become another file's.
        std::mem::forget(file);
        return;
    }
    *lock() = Some(file);
}

fn unavailable(error: &std::io::Error) {
    tracing::warn!(kind = ?error.kind(), "run marker unavailable; an unclean end of this run will not be noticed");
}

/// The last sign of life, for a run that ends without finishing a shutdown.
pub(crate) fn touch() {
    if let Ok(guard) = MARKER.try_lock() {
        if let Some(file) = guard.as_ref() {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

/// A stop was requested. The signal handler has said so already, except for a
/// signal whose handler was not ours to replace.
pub(crate) fn stop_requested() {
    mark_stopping(DESCRIPTOR.load(Ordering::SeqCst));
}

fn mark_stopping(descriptor: libc::c_int) {
    if STATE
        .compare_exchange(RUNNING, STOPPING, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        mark(descriptor, STOPPING);
        // A failure written meanwhile must stay the last word.
        if STATE.load(Ordering::SeqCst) == FAILED {
            mark(descriptor, FAILED);
        }
    }
}

/// This run failed. Called on a panic, before a fatal exit, and on an abort;
/// async-signal-safe.
pub fn failed() {
    STATE.store(FAILED, Ordering::SeqCst);
    mark(DESCRIPTOR.load(Ordering::SeqCst), FAILED);
}

/// Whether this process wrote the marker, rather than a child forked from it.
fn owned() -> bool {
    // SAFETY: getpid is async-signal-safe and has no preconditions.
    OWNER.load(Ordering::SeqCst) == unsafe { libc::getpid() }
}

fn mark(descriptor: libc::c_int, state: u8) {
    if descriptor >= 0 && owned() {
        // SAFETY: async-signal-safe, writes one byte of a live local, and the
        // descriptor stays the marker's.
        unsafe { libc::pwrite(descriptor, (&raw const state).cast(), 1, 0) };
    }
}

/// The shutdown finished. Emptied in place: the lock belongs to this file.
pub(crate) fn finish() {
    let Some(file) = lock().take() else { return };
    DESCRIPTOR.store(-1, Ordering::SeqCst);
    if let Err(error) = file.set_len(0).and_then(|()| file.sync_all()) {
        tracing::warn!(kind = ?error.kind(), "run marker not cleared; the next start will report an unfinished end");
    }
    std::mem::forget(file);
}

fn lock() -> std::sync::MutexGuard<'static, Option<File>> {
    MARKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Opens and locks the marker. The lock is refused while another server runs.
fn open(data_dir: &Path) -> std::io::Result<File> {
    std::fs::create_dir_all(data_dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(data_dir.join(NAME))?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    fs2::FileExt::try_lock_exclusive(&file)?;
    Ok(file)
}

fn take_previous(
    file: &mut File,
    data_dir: &Path,
    fatal_log: Option<&Path>,
    marker: &Marker,
) -> std::io::Result<Option<UnfinishedPreviousRun>> {
    let last_sign_of_life = file.metadata()?.modified().ok();
    let mut text = Vec::new();
    std::io::Read::by_ref(file)
        .take(MAX_BYTES)
        .read_to_end(&mut text)?;
    // A signal that arrived while a shutdown finished leaves its byte alone.
    let Some((state, text)) = text.split_first().filter(|(_, text)| !text.is_empty()) else {
        return Ok(None);
    };
    let end = if *state == STOPPING {
        UnfinishedRunEnd::RequestedStopUnfinished
    } else {
        UnfinishedRunEnd::Unclean
    };
    Ok(Some(unfinished(
        end,
        text,
        last_sign_of_life,
        data_dir,
        fatal_log,
        marker,
    )))
}

fn write(file: &mut File, marker: &Marker) -> std::io::Result<()> {
    let mut text = vec![RUNNING];
    serde_json::to_writer(&mut text, marker)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&text)?;
    file.set_len(text.len() as u64)?;
    file.sync_all()
}

fn unfinished(
    end: UnfinishedRunEnd,
    text: &[u8],
    last_sign_of_life: Option<SystemTime>,
    data_dir: &Path,
    fatal_log: Option<&Path>,
    now: &Marker,
) -> UnfinishedPreviousRun {
    let before: Option<Marker> = serde_json::from_slice(text).ok();
    let boot = before.as_ref().and_then(|before| before.boot.as_ref());
    let host_restart = match (boot, now.boot.as_ref()) {
        (Some(before), Some(now)) if before == now => HostRestart::NotRestarted,
        (Some(_), Some(_)) => HostRestart::Restarted,
        _ => HostRestart::Unknown,
    };
    let evidence_paths = before.as_ref().map_or_else(Vec::new, |before| {
        evidence(data_dir, fatal_log, before.started_at, now.started_at)
    });
    UnfinishedPreviousRun {
        end,
        run: before.map(|before| UnfinishedRunIdentity {
            pid: before.pid,
            version: before.version,
            git_sha: before.git_sha,
            started_at: before.started_at,
        }),
        last_sign_of_life: last_sign_of_life.map(DateTime::from),
        host_restart,
        evidence_paths,
    }
}

/// Diagnostics whose times fall in that run. Their contents are not read.
fn evidence(
    data_dir: &Path,
    fatal_log: Option<&Path>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<String> {
    let records = std::fs::read_dir(data_dir.join(crate::pool_flight_record::DIRECTORY))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path());
    let mut found: Vec<(SystemTime, PathBuf)> = fatal_log
        .map(Path::to_path_buf)
        .into_iter()
        .chain(records)
        .filter_map(|path| {
            let metadata = std::fs::symlink_metadata(&path).ok()?;
            let modified = metadata.modified().ok()?;
            let time = DateTime::<Utc>::from(modified);
            (metadata.is_file() && time >= from && time < to).then_some((modified, path))
        })
        .collect();
    found.sort();
    found
        .into_iter()
        .rev()
        .take(MAX_EVIDENCE)
        .map(|(_, path)| path.display().to_string())
        .collect()
}

fn report(previous: &UnfinishedPreviousRun) {
    let run = previous.run.as_ref();
    macro_rules! line {
        ($level:ident, $message:literal) => {
            tracing::$level!(
                previous_pid = run.map(|run| run.pid),
                previous_version = run.map(|run| run.version.as_str()),
                previous_git_sha = run.map(|run| run.git_sha.as_str()),
                previous_started_at = run.map(|run| run.started_at.to_rfc3339()),
                last_sign_of_life = previous.last_sign_of_life.map(|time| time.to_rfc3339()),
                host_restart = ?previous.host_restart,
                evidence = ?previous.evidence_paths,
                $message
            )
        };
    }
    match previous.end {
        UnfinishedRunEnd::Unclean => line!(warn, "the previous run ended uncleanly"),
        UnfinishedRunEnd::RequestedStopUnfinished => line!(
            info,
            "a requested stop of the previous run did not finish in time"
        ),
    }
}

const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// Until the server waits for stop signals, one ends the process at once: that is a
/// requested stop too, so it empties the marker on its way out. Afterwards the
/// runtime calls this handler before its own, and it records the request, which a
/// process that is then killed could no longer do.
fn catch_stop_signals() {
    for signal in STOP_SIGNALS {
        install(signal, on_stop);
    }
    install(libc::SIGABRT, on_abort);
}

fn install(signal: libc::c_int, handler: extern "C" fn(libc::c_int)) {
    // SAFETY: the handlers only make async-signal-safe calls. A signal that was
    // ignored when this process began stays ignored.
    unsafe {
        let mut before: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(signal, std::ptr::null(), &raw mut before) != 0
            || before.sa_sigaction != libc::SIG_DFL
        {
            return;
        }
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&raw mut action.sa_mask);
        libc::sigaction(signal, &raw const action, std::ptr::null_mut());
    }
}

extern "C" fn on_abort(signal: libc::c_int) {
    failed();
    // SAFETY: async-signal-safe. The default action ends the process as an abort.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

extern "C" fn on_stop(signal: libc::c_int) {
    // SAFETY: each call is async-signal-safe, the marker's file is never closed, and
    // the interrupted code gets its `errno` back.
    unsafe {
        let errno = errno_location();
        let before = *errno;
        if AWAITED.load(Ordering::SeqCst) {
            mark_stopping(DESCRIPTOR.load(Ordering::SeqCst));
        } else {
            let descriptor = DESCRIPTOR.swap(-1, Ordering::SeqCst);
            if descriptor >= 0 && owned() {
                libc::ftruncate(descriptor, 0);
            }
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
        *errno = before;
    }
}

fn errno_location() -> *mut libc::c_int {
    // SAFETY: both return this thread's own location.
    #[cfg(target_os = "macos")]
    unsafe {
        libc::__error()
    }
    #[cfg(not(target_os = "macos"))]
    unsafe {
        libc::__errno_location()
    }
}

/// The server now waits for stop signals, which run the shutdown that clears the
/// marker.
pub(crate) fn stop_signals_are_awaited() {
    AWAITED.store(true, Ordering::SeqCst);
}

#[cfg(test)]
mod tests;
