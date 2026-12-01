//! Whether the previous run of this server ended cleanly (REQ-DEPLOY-006C).
//!
//! One file in the data directory holds the running server's identity and is
//! emptied when a shutdown finishes. Text found at startup is a run that did not.
//! The file's lock tells an unclean end from a server that is still running.
//! Nothing here can stop a startup or a shutdown.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::io::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

const NAME: &str = "run-marker.json";
const MAX_BYTES: u64 = 4 * 1024;
const MAX_EVIDENCE: usize = 8;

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
pub struct UncleanRunIdentity {
    pub pid: u32,
    pub version: String,
    pub git_sha: String,
    pub started_at: DateTime<Utc>,
}

/// The run before this one did not finish a shutdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct UncleanPreviousRun {
    /// `None` when the marker could not be understood.
    pub run: Option<UncleanRunIdentity>,
    /// Accurate to about a minute.
    pub last_sign_of_life: Option<DateTime<Utc>>,
    pub host_restart: HostRestart,
    /// Diagnostics written during that run.
    pub evidence_paths: Vec<String>,
}

static MARKER: Mutex<Option<File>> = Mutex::new(None);
static PREVIOUS: OnceLock<UncleanPreviousRun> = OnceLock::new();
/// The marker to empty when a stop signal ends the process at once, if there is one.
static EARLY: AtomicI32 = AtomicI32::new(-1);
/// Whether stop signals now run the shutdown that clears the marker.
static AWAITED: AtomicBool = AtomicBool::new(false);

pub(crate) fn previous() -> Option<UncleanPreviousRun> {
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
    if let Err(error) = open(data_dir).and_then(|mut file| {
        let previous = take_previous(&mut file, data_dir, fatal_log, &marker)?;
        // Before the marker is written, so that a stop never leaves it behind.
        EARLY.store(file.as_raw_fd(), Ordering::SeqCst);
        catch_early_stop_signals();
        // The descriptor must not outlive the file in the handler.
        write(&mut file, &marker).inspect_err(|_| EARLY.store(-1, Ordering::SeqCst))?;
        if let Some(previous) = previous {
            report(&previous);
            let _ = PREVIOUS.set(previous);
        }
        *lock() = Some(file);
        Ok(())
    }) {
        tracing::warn!(kind = ?error.kind(), "run marker unavailable; an unclean end of this run will not be noticed");
    }
}

/// The last sign of life, for a run that ends without finishing a shutdown.
pub(crate) fn touch() {
    if let Ok(guard) = MARKER.try_lock() {
        if let Some(file) = guard.as_ref() {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

/// The shutdown finished. Emptied in place: the lock belongs to this file.
pub(crate) fn finish() {
    let Some(file) = lock().take() else { return };
    if let Err(error) = file.set_len(0).and_then(|()| file.sync_all()) {
        tracing::warn!(kind = ?error.kind(), "run marker not cleared; the next start will report an unclean end");
    }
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
) -> std::io::Result<Option<UncleanPreviousRun>> {
    let last_sign_of_life = file.metadata()?.modified().ok();
    let mut text = Vec::new();
    std::io::Read::by_ref(file)
        .take(MAX_BYTES)
        .read_to_end(&mut text)?;
    Ok((!text.is_empty()).then(|| unclean(&text, last_sign_of_life, data_dir, fatal_log, marker)))
}

fn write(file: &mut File, marker: &Marker) -> std::io::Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&serde_json::to_vec(marker)?)?;
    file.sync_all()
}

fn unclean(
    text: &[u8],
    last_sign_of_life: Option<SystemTime>,
    data_dir: &Path,
    fatal_log: Option<&Path>,
    now: &Marker,
) -> UncleanPreviousRun {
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
    UncleanPreviousRun {
        run: before.map(|before| UncleanRunIdentity {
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

fn report(previous: &UncleanPreviousRun) {
    let run = previous.run.as_ref();
    tracing::warn!(
        previous_pid = run.map(|run| run.pid),
        previous_version = run.map(|run| run.version.as_str()),
        previous_git_sha = run.map(|run| run.git_sha.as_str()),
        previous_started_at = run.map(|run| run.started_at.to_rfc3339()),
        last_sign_of_life = previous.last_sign_of_life.map(|time| time.to_rfc3339()),
        host_restart = ?previous.host_restart,
        evidence = ?previous.evidence_paths,
        "the previous run ended uncleanly"
    );
}

const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// Until the server waits for stop signals, one ends the process at once. That is
/// a requested stop too, so it empties the marker on its way out.
fn catch_early_stop_signals() {
    for signal in STOP_SIGNALS {
        // SAFETY: the handler only makes async-signal-safe calls. A signal that was
        // ignored when this process began stays ignored.
        unsafe {
            let mut before: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &raw mut before) != 0
                || before.sa_sigaction != libc::SIG_DFL
            {
                continue;
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = early_stop as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&raw mut action.sa_mask);
            libc::sigaction(signal, &raw const action, std::ptr::null_mut());
        }
    }
}

extern "C" fn early_stop(signal: libc::c_int) {
    if AWAITED.load(Ordering::SeqCst) {
        return;
    }
    let descriptor = EARLY.swap(-1, Ordering::SeqCst);
    // SAFETY: each call is async-signal-safe, and the marker stays open until
    // `finish`, which runs only after `stop_signals_are_awaited`.
    unsafe {
        if descriptor >= 0 {
            libc::ftruncate(descriptor, 0);
        }
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// The server now waits for stop signals, which run the shutdown that clears the
/// marker. Their runtime calls the handlers installed before it, which do nothing.
pub(crate) fn stop_signals_are_awaited() {
    AWAITED.store(true, Ordering::SeqCst);
    EARLY.store(-1, Ordering::SeqCst);
}

#[cfg(test)]
mod tests;
