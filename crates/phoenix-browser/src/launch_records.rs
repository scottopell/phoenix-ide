//! Durable launch records and the startup reclamation of abandoned launches.
//!
//! Records live in the Phoenix state directory. The marker inside a profile
//! cannot establish ownership for this purpose: profiles sit under the system
//! temp directory, whose periodic cleaner deletes files unread for days.

use crate::owner_guard::{self, Observed, Presence};
use phoenix_core::process_identity::{current_process_identity, ProcessIdentity};
use phoenix_core::runtime_env::PhoenixRuntimeEnvironment;
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

const RECORD_VERSION: u32 = 1;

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

#[derive(Debug)]
pub(crate) struct LaunchRecords {
    directory: PathBuf,
    tmp_root: PathBuf,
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
        }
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
        loop {
            // SAFETY: the descriptor is owned by `file` for the whole call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(RegistryLock(file));
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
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

    fn load(&self) -> io::Result<Vec<LaunchRecord>> {
        let entries = match std::fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut records = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let parsed = match std::fs::read(&path) {
                Ok(bytes) => serde_json::from_slice::<LaunchRecord>(&bytes),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            match parsed {
                Ok(record)
                    if record.version == RECORD_VERSION
                        && self.path(&record.launch_uuid) == path =>
                {
                    records.push(record);
                }
                Ok(_) | Err(_) => {
                    tracing::warn!(record = %path.display(), "unrecognized browser launch record left alone");
                }
            }
        }
        Ok(records)
    }

    /// End every Chrome, and remove every profile, whose recorded owner is
    /// proven dead. Blocking.
    pub(crate) fn reclaim_abandoned(&self) -> io::Result<Vec<(String, Verdict)>> {
        let mut verdicts = Vec::new();
        for record in self.load()? {
            let verdict = self
                .reclaim(&record)
                .unwrap_or(Verdict::Spared("host inspection failed"));
            match &verdict {
                Verdict::Reclaimed => tracing::info!(
                    launch_uuid = %record.launch_uuid,
                    profile = %record.profile.display(),
                    "reclaimed browser launch abandoned by a dead owner"
                ),
                Verdict::Spared(reason) => tracing::info!(
                    launch_uuid = %record.launch_uuid,
                    profile = %record.profile.display(),
                    reason,
                    "browser launch left alone"
                ),
            }
            verdicts.push((record.launch_uuid, verdict));
        }
        Ok(verdicts)
    }

    fn reclaim(&self, record: &LaunchRecord) -> io::Result<Verdict> {
        match owner_guard::presence(record.owner.into()) {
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
                .is_none_or(|chrome| owner_guard::presence(chrome.into()) == Presence::Gone);
            let profile_gone = std::fs::symlink_metadata(&record.profile)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
            if chrome_gone && profile_gone {
                self.forget(&record.launch_uuid);
                return Ok(Verdict::Reclaimed);
            }
            return Ok(Verdict::Spared("profile is outside this scratch root"));
        }
        if let Some(chrome) = record.chrome {
            let chrome = ProcessIdentity::from(chrome);
            match owner_guard::presence(chrome) {
                Presence::Unknown => return Ok(Verdict::Spared("Chrome state is unknown")),
                Presence::Present => {
                    if !is_recorded_chrome(chrome, record) {
                        return Ok(Verdict::Spared("process is not the recorded Chrome"));
                    }
                    if !owner_guard::terminate(chrome, record.launch_group) {
                        return Ok(Verdict::Spared("Chrome did not exit"));
                    }
                }
                Presence::Gone => {}
            }
        }
        let _lock = self.lock()?;
        // A later launch may have taken the same profile path meanwhile.
        let taken = self.load()?.iter().any(|other| {
            other.profile == record.profile
                && other.launch_uuid != record.launch_uuid
                && owner_guard::presence(other.owner.into()) != Presence::Gone
        });
        if taken {
            return Ok(Verdict::Spared("profile belongs to another live owner"));
        }
        if profile_in_use(&record.profile)? {
            return Ok(Verdict::Spared("a process still uses the profile"));
        }
        match std::fs::symlink_metadata(&record.profile) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(metadata) => {
                // SAFETY: geteuid has no preconditions.
                if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
                    return Ok(Verdict::Spared("profile is not an owned directory"));
                }
                if !crate::session::profile_marker_permits(&record.profile, &record.launch_uuid) {
                    return Ok(Verdict::Spared("profile is marked by another launch"));
                }
                std::fs::remove_dir_all(&record.profile)?;
            }
        }
        self.forget(&record.launch_uuid);
        Ok(Verdict::Reclaimed)
    }
}

fn profile_argument(profile: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut argument = b"--user-data-dir=".to_vec();
    argument.extend_from_slice(profile.as_os_str().as_bytes());
    argument
}

/// The live process matches the record by birth, user, arguments and, for a
/// launch group, group leadership.
fn is_recorded_chrome(chrome: ProcessIdentity, record: &LaunchRecord) -> bool {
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
        && owner_guard::arguments(chrome.pid)
            .is_some_and(|arguments| arguments.contains(&expected))
}

fn profile_in_use(profile: &Path) -> io::Result<bool> {
    let expected = profile_argument(profile);
    Ok(owner_guard::all_pids()?.into_iter().any(|pid| {
        owner_guard::arguments(pid).is_some_and(|arguments| arguments.contains(&expected))
    }))
}

#[cfg(test)]
mod tests;
