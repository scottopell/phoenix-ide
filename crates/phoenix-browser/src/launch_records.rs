//! Durable launch records and the startup reclamation of abandoned launches.
//!
//! Records live in the Phoenix state directory. The marker inside a profile
//! cannot establish ownership for this purpose: profiles sit under the system
//! temp directory, whose periodic cleaner deletes files unread for days.

use crate::owner_guard::{self, HostScope, Observed, Presence};
use phoenix_core::process_identity::{current_process_identity, ProcessIdentity};
use phoenix_core::runtime_env::PhoenixRuntimeEnvironment;
use phoenix_time::{Duration, Instant};
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const RECORD_VERSION: u32 = 1;
const LOCK_LIMIT: Duration = Duration::from_secs(5);
/// How long one process may keep its arguments unreadable.
const ARGUMENTS_LIMIT: Duration = Duration::from_millis(500);
/// How long reclamation waits out processes that outlive the recorded root.
const RESIDUE_LIMIT: Duration = Duration::from_secs(5);
const PROFILE_IN_USE: Verdict = Verdict::Spared("a process still uses the profile");
/// No further record is begun after this long.
const SWEEP_LIMIT: Duration = Duration::from_secs(30);
/// How long a launch waits for a running sweep before proceeding without it.
const SWEEP_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct RecordedProcess {
    pid: u32,
    start_time: u128,
}

impl From<ProcessIdentity> for RecordedProcess {
    fn from(identity: ProcessIdentity) -> Self {
        Self {
            pid: identity.pid,
            start_time: identity.start_time,
        }
    }
}

impl From<RecordedProcess> for ProcessIdentity {
    fn from(recorded: RecordedProcess) -> Self {
        Self {
            pid: recorded.pid,
            start_time: recorded.start_time,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct LaunchRecord {
    version: u32,
    launch_uuid: String,
    profile: PathBuf,
    /// Where the process identities hold. Null when the host would not say,
    /// which makes the launch unreclaimable.
    host: Option<HostScope>,
    owner: RecordedProcess,
    /// Null until the spawned root has been identified.
    chrome: Option<RecordedProcess>,
    launch_group: bool,
}

/// What reclamation concluded about one record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Nothing of the launch remains; its record is gone too.
    Reclaimed,
    /// Left entirely alone, with the reason.
    Spared(&'static str),
}

/// What reclamation asks of the host.
#[derive(Debug, Clone, Copy)]
struct Probes {
    presence: fn(ProcessIdentity) -> Presence,
    arguments: fn(u32) -> Option<Vec<Vec<u8>>>,
    host: fn() -> Option<HostScope>,
    remove: fn(&Path) -> io::Result<()>,
}

impl Default for Probes {
    fn default() -> Self {
        Self {
            presence: owner_guard::presence,
            arguments: owner_guard::arguments,
            host: owner_guard::host_scope,
            remove: |path| std::fs::remove_dir_all(path),
        }
    }
}

#[derive(Debug)]
pub(crate) struct LaunchRecords {
    directory: PathBuf,
    tmp_root: PathBuf,
    lock_limit: Duration,
    residue_limit: Duration,
    probes: Probes,
    sweep: Arc<tokio::sync::Mutex<()>>,
    #[cfg(test)]
    waiting: tokio::sync::Notify,
}

struct Loaded {
    records: Vec<LaunchRecord>,
    /// Records this build cannot interpret, with the profile when it is legible.
    unrecognized: Vec<Option<PathBuf>>,
}

/// Run blocking work that process exit does not wait for.
async fn detached<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("browser-launches".into())
        .spawn(move || {
            let _ = sender.send(work());
        })?;
    receiver
        .await
        .map_err(|_| io::Error::other("browser launch record worker panicked"))?
}

/// Holds the registry lock. Publishing a launch and deleting a profile are
/// mutually exclusive across every Phoenix process sharing the state directory.
pub(crate) struct RegistryLock(std::fs::File);

impl Drop for RegistryLock {
    fn drop(&mut self) {
        // SAFETY: unlocks the descriptor this value owns.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl LaunchRecords {
    pub(crate) fn new(environment: &PhoenixRuntimeEnvironment) -> Self {
        Self {
            directory: environment.phoenix_home().join("browser-launches"),
            tmp_root: environment.tmp_root().to_path_buf(),
            lock_limit: LOCK_LIMIT,
            residue_limit: RESIDUE_LIMIT,
            probes: Probes::default(),
            sweep: Arc::default(),
            #[cfg(test)]
            waiting: tokio::sync::Notify::new(),
        }
    }

    /// Begin a sweep. Launches through these records wait for it, for a bounded
    /// time, from the moment this returns.
    pub(crate) fn start_sweep(self: &Arc<Self>) {
        let Ok(running) = self.sweep.clone().try_lock_owned() else {
            return;
        };
        let records = self.clone();
        tokio::spawn(async move {
            if let Err(error) = detached(move || records.reclaim_abandoned()).await {
                tracing::warn!(%error, "abandoned browser launches were not inspected");
            }
            drop(running);
        });
    }

    /// Wait, for a bounded time, for a running sweep. A launch does so before it
    /// looks at its profile: the sweep may be about to remove one that would
    /// otherwise refuse the launch.
    pub(crate) async fn wait_for_sweep(&self) {
        #[cfg(test)]
        self.waiting.notify_one();
        if phoenix_time::timer::timeout(SWEEP_WAIT, self.sweep.lock())
            .await
            .is_err()
        {
            tracing::warn!("browser launch proceeds while the startup sweep is still running");
        }
    }

    /// Stand in for a running sweep.
    #[cfg(test)]
    pub(crate) async fn hold_sweep(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.sweep.clone().lock_owned().await
    }

    #[cfg(test)]
    pub(crate) async fn launch_is_waiting(&self) -> bool {
        phoenix_time::timer::timeout(Duration::from_secs(20), self.waiting.notified())
            .await
            .is_ok()
    }

    pub(crate) async fn claim(
        self: &Arc<Self>,
        launch_uuid: String,
        profile: PathBuf,
        launch_group: bool,
    ) -> io::Result<()> {
        let records = self.clone();
        detached(move || {
            let lock = records.lock()?;
            records.publish(&lock, &launch_uuid, &profile, None, launch_group)?;
            std::fs::create_dir_all(&profile)
        })
        .await
    }

    pub(crate) async fn identify(
        self: &Arc<Self>,
        launch_uuid: String,
        profile: PathBuf,
        chrome: Option<ProcessIdentity>,
        launch_group: bool,
    ) -> io::Result<()> {
        let records = self.clone();
        detached(move || {
            let lock = records.lock()?;
            records.publish(&lock, &launch_uuid, &profile, chrome, launch_group)
        })
        .await
    }

    pub(crate) fn lock(&self) -> io::Result<RegistryLock> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.directory)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(self.directory.join("lock"))?;
        let deadline = Instant::now() + self.lock_limit;
        loop {
            // SAFETY: the descriptor is owned by `file` for the whole call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(RegistryLock(file));
            }
            let error = io::Error::last_os_error();
            if !matches!(
                error.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                return Err(error);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "browser launch lock is held elsewhere",
                ));
            }
            phoenix_time::sleep_blocking(Duration::from_millis(10));
        }
    }

    fn path(&self, launch_uuid: &str) -> PathBuf {
        self.directory.join(format!("{launch_uuid}.json"))
    }

    /// Record this process as the owner of a launch that is about to spawn, or,
    /// with `chrome`, has spawned.
    pub(crate) fn publish(
        &self,
        _lock: &RegistryLock,
        launch_uuid: &str,
        profile: &Path,
        chrome: Option<ProcessIdentity>,
        launch_group: bool,
    ) -> io::Result<()> {
        let owner = current_process_identity(std::process::id())
            .ok_or_else(|| io::Error::other("owner identity is not observable"))?;
        let record = LaunchRecord {
            version: RECORD_VERSION,
            launch_uuid: launch_uuid.to_owned(),
            profile: profile.to_path_buf(),
            host: (self.probes.host)(),
            owner: owner.into(),
            chrome: chrome.map(Into::into),
            launch_group,
        };
        let bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
        let staged = self.directory.join(format!("{launch_uuid}.tmp"));
        std::fs::write(&staged, bytes)?;
        std::fs::rename(staged, self.path(launch_uuid))
    }

    /// Forget a launch whose process and profile are proven gone.
    pub(crate) fn forget(&self, launch_uuid: &str) {
        if let Err(error) = std::fs::remove_file(self.path(launch_uuid)) {
            if error.kind() != io::ErrorKind::NotFound {
                tracing::warn!(%error, launch_uuid, "browser launch record could not be removed");
            }
        }
    }

    fn load(&self) -> io::Result<Loaded> {
        let mut loaded = Loaded {
            records: Vec::new(),
            unrecognized: Vec::new(),
        };
        let entries = match std::fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(loaded),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            match serde_json::from_slice::<LaunchRecord>(&bytes) {
                Ok(record)
                    if record.version == RECORD_VERSION
                        && self.path(&record.launch_uuid) == path =>
                {
                    loaded.records.push(record);
                }
                Ok(_) | Err(_) => {
                    tracing::warn!(record = %path.display(), "unrecognized browser launch record left alone");
                    loaded.unrecognized.push(
                        serde_json::from_slice::<serde_json::Value>(&bytes)
                            .ok()
                            .and_then(|value| Some(value.get("profile")?.as_str()?.into())),
                    );
                }
            }
        }
        Ok(loaded)
    }

    /// End every Chrome, and remove every profile, whose recorded owner is
    /// proven dead. Blocking, and bounded except for file deletion.
    pub(crate) fn reclaim_abandoned(&self) -> io::Result<Vec<(String, Verdict)>> {
        let deadline = Instant::now() + SWEEP_LIMIT;
        let mut verdicts = Vec::new();
        for record in self.load()?.records {
            let launch_uuid = record.launch_uuid.clone();
            let profile = record.profile.display().to_string();
            let verdict = if Instant::now() < deadline {
                self.reclaim(&record).unwrap_or_else(|error| {
                    tracing::warn!(%error, %launch_uuid, %profile, "browser launch inspection failed");
                    Verdict::Spared("host inspection failed")
                })
            } else {
                Verdict::Spared("the sweep ran out of time")
            };
            match &verdict {
                Verdict::Reclaimed => {
                    tracing::info!(%launch_uuid, %profile, "reclaimed browser launch abandoned by a dead owner");
                }
                Verdict::Spared("owner is alive") => {
                    tracing::debug!(%launch_uuid, %profile, "browser launch has a live owner");
                }
                Verdict::Spared(reason) => {
                    tracing::warn!(%launch_uuid, %profile, reason, "browser launch left alone");
                }
            }
            verdicts.push((launch_uuid, verdict));
        }
        Ok(verdicts)
    }

    /// Whether an identity in `record` is still the process it was recorded as.
    /// Outside the record's own host, boot and PID namespace nothing observed
    /// here says anything about it.
    fn presence(&self, record: &LaunchRecord, process: RecordedProcess) -> Presence {
        match (&record.host, (self.probes.host)()) {
            (Some(recorded), Some(current)) if *recorded == current => {
                (self.probes.presence)(process.into())
            }
            _ => Presence::Unknown,
        }
    }

    /// Where a profile is moved, under the lock, before its slow deletion.
    fn tombstone(&self, record: &LaunchRecord) -> PathBuf {
        self.tmp_root
            .join(format!(".phoenix-reclaimed-{}", record.launch_uuid))
    }

    fn reclaim(&self, record: &LaunchRecord) -> io::Result<Verdict> {
        match self.presence(record, record.owner) {
            Presence::Present => return Ok(Verdict::Spared("owner is alive")),
            Presence::Unknown => return Ok(Verdict::Spared("owner state is unknown")),
            Presence::Gone => {}
        }
        let in_scope = record.profile.parent() == Some(self.tmp_root.as_path())
            && record
                .profile
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with(crate::session::USER_DATA_DIR_PREFIX)
                        || name.starts_with(crate::session::CLI_PROFILE_PREFIX)
                });
        if !in_scope {
            let chrome_gone = record
                .chrome
                .is_none_or(|chrome| self.presence(record, chrome) == Presence::Gone);
            let profile_gone = std::fs::symlink_metadata(&record.profile)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
            if chrome_gone && profile_gone {
                self.forget(&record.launch_uuid);
                return Ok(Verdict::Reclaimed);
            }
            return Ok(Verdict::Spared("profile is outside this scratch root"));
        }
        if let Some(chrome) = record.chrome {
            match self.presence(record, chrome) {
                Presence::Unknown => return Ok(Verdict::Spared("Chrome state is unknown")),
                Presence::Present => {
                    let chrome = ProcessIdentity::from(chrome);
                    if !self.is_recorded_chrome(chrome, record) {
                        return Ok(Verdict::Spared("process is not the recorded Chrome"));
                    }
                    if !owner_guard::terminate(chrome, record.launch_group) {
                        return Ok(Verdict::Spared("Chrome did not exit"));
                    }
                }
                Presence::Gone => {}
            }
        }
        self.remove_profile(record)
    }

    /// Remove the profile, waiting a bounded time for what the recorded root
    /// left running. Processes outside its launch group cannot be ended here,
    /// because nothing identifies them, and the sweep has no later turn.
    /// - One that names the profile keeps it in use until it exits.
    /// - One that holds a directory of it open can add a file during removal,
    ///   which fails with ENOTEMPTY.
    /// - One that knows its path can create it again after it was moved.
    fn remove_profile(&self, record: &LaunchRecord) -> io::Result<Verdict> {
        let deadline = Instant::now() + self.residue_limit;
        loop {
            let residue = match self.remove_profile_once(record)? {
                Removal::Done => {
                    self.forget(&record.launch_uuid);
                    return Ok(Verdict::Reclaimed);
                }
                Removal::Refused(verdict) => return Ok(verdict),
                Removal::Residue(verdict) => verdict,
            };
            if Instant::now() >= deadline {
                return Ok(residue);
            }
            phoenix_time::sleep_blocking(Duration::from_millis(20));
        }
    }

    fn remove_profile_once(&self, record: &LaunchRecord) -> io::Result<Removal> {
        // Also finishes a removal that was interrupted or failed earlier.
        if !self.remove_tombstone(record)? {
            return Ok(Removal::Residue(Verdict::Spared(
                "a process keeps writing to the profile",
            )));
        }
        match self.detach_profile(record)? {
            Some(PROFILE_IN_USE) => return Ok(Removal::Residue(PROFILE_IN_USE)),
            Some(verdict) => return Ok(Removal::Refused(verdict)),
            None => {}
        }
        if !self.remove_tombstone(record)? {
            return Ok(Removal::Residue(Verdict::Spared(
                "a process keeps writing to the profile",
            )));
        }
        match std::fs::symlink_metadata(&record.profile) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Removal::Done),
            Err(error) => Err(error),
            Ok(_) => Ok(Removal::Residue(Verdict::Spared(
                "a process recreated the profile",
            ))),
        }
    }

    /// Whether nothing is left of the moved profile.
    fn remove_tombstone(&self, record: &LaunchRecord) -> io::Result<bool> {
        match (self.probes.remove)(&self.tombstone(record)) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Something inside may have gone first, so look again.
                match std::fs::symlink_metadata(self.tombstone(record)) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
                    Err(error) => Err(error),
                    Ok(_) => Ok(false),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Move an unused profile out of every launch's way, or say why not.
    fn detach_profile(&self, record: &LaunchRecord) -> io::Result<Option<Verdict>> {
        let _lock = self.lock()?;
        // A later launch may have taken the same profile path meanwhile.
        let loaded = self.load()?;
        let taken = loaded.records.iter().any(|other| {
            other.profile == record.profile
                && other.launch_uuid != record.launch_uuid
                && self.presence(other, other.owner) != Presence::Gone
        });
        if taken {
            return Ok(Some(Verdict::Spared(
                "profile belongs to another live owner",
            )));
        }
        let illegible = loaded.unrecognized.iter().any(|profile| {
            profile
                .as_ref()
                .is_none_or(|profile| *profile == record.profile)
        });
        if illegible {
            return Ok(Some(Verdict::Spared(
                "an unrecognized record may claim the profile",
            )));
        }
        match self.profile_use(&record.profile)? {
            ProfileUse::Unused => {}
            ProfileUse::Used => {
                return Ok(Some(PROFILE_IN_USE));
            }
            ProfileUse::Unknown(pid) => {
                tracing::warn!(pid, "process arguments are unreadable");
                return Ok(Some(Verdict::Spared("a process hides its arguments")));
            }
        }
        match std::fs::symlink_metadata(&record.profile) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
            Ok(metadata) => {
                // SAFETY: geteuid has no preconditions.
                if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
                    return Ok(Some(Verdict::Spared("profile is not an owned directory")));
                }
                if !crate::session::profile_marker_permits(&record.profile, &record.launch_uuid) {
                    return Ok(Some(Verdict::Spared("profile is marked by another launch")));
                }
                std::fs::rename(&record.profile, self.tombstone(record))?;
                Ok(None)
            }
        }
    }

    /// The live process matches the record by birth, user, arguments and, for a
    /// launch group, group leadership.
    fn is_recorded_chrome(&self, chrome: ProcessIdentity, record: &LaunchRecord) -> bool {
        let Observed::Live {
            start_time,
            group,
            uid,
        } = owner_guard::observe(chrome.pid)
        else {
            return false;
        };
        let expected = profile_argument(&record.profile);
        start_time == chrome.start_time
            // SAFETY: geteuid has no preconditions.
            && uid == unsafe { libc::geteuid() }
            && (!record.launch_group || u32::try_from(group) == Ok(chrome.pid))
            && (self.probes.arguments)(chrome.pid)
                .is_some_and(|arguments| arguments.contains(&expected))
    }

    /// A process briefly has no readable arguments while it execs or exits, so
    /// hiding them counts only once it persists.
    fn settled_arguments(&self, pid: u32) -> Settled {
        let deadline = Instant::now() + ARGUMENTS_LIMIT;
        loop {
            // Another user's process cannot be using an owned profile.
            if owner_guard::beyond_reach(pid) || owner_guard::observe(pid) == Observed::Gone {
                return Settled::NotOurs;
            }
            if let Some(arguments) = (self.probes.arguments)(pid) {
                return Settled::Arguments(arguments);
            }
            if Instant::now() >= deadline {
                return Settled::Hidden;
            }
            phoenix_time::sleep_blocking(Duration::from_millis(10));
        }
    }

    fn profile_use(&self, profile: &Path) -> io::Result<ProfileUse> {
        let used = |arguments: &[Vec<u8>]| {
            arguments
                .iter()
                .any(|argument| names_profile(argument, profile))
        };
        for pid in owner_guard::all_pids()? {
            match (self.probes.arguments)(pid) {
                Some(arguments) if used(&arguments) => return Ok(ProfileUse::Used),
                Some(_) => {}
                None => match self.settled_arguments(pid) {
                    Settled::Arguments(arguments) if used(&arguments) => {
                        return Ok(ProfileUse::Used);
                    }
                    Settled::Hidden => return Ok(ProfileUse::Unknown(pid)),
                    Settled::NotOurs | Settled::Arguments(_) => {}
                },
            }
        }
        Ok(ProfileUse::Unused)
    }
}

enum Removal {
    Done,
    /// Something that can end by itself stands in the way.
    Residue(Verdict),
    Refused(Verdict),
}

enum Settled {
    NotOurs,
    Arguments(Vec<Vec<u8>>),
    Hidden,
}

#[derive(Debug, PartialEq, Eq)]
enum ProfileUse {
    Unused,
    Used,
    /// This user's process will not show its arguments.
    Unknown(u32),
}

fn profile_argument(profile: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut argument = b"--user-data-dir=".to_vec();
    argument.extend_from_slice(profile.as_os_str().as_bytes());
    argument
}

/// Whether `argument` names the profile, alone or inside a longer string.
/// Chrome's helpers on Linux are believed, unchecked there, to replace their
/// arguments with one space-joined string. Matching too much only spares a profile.
fn names_profile(argument: &[u8], profile: &Path) -> bool {
    let expected = profile_argument(profile);
    argument
        .windows(expected.len())
        .enumerate()
        .any(|(start, window)| {
            window == expected
                && argument
                    .get(start + expected.len())
                    .is_none_or(|next| !next.is_ascii_alphanumeric() && !b"-_.".contains(next))
        })
}

#[cfg(test)]
mod tests;
