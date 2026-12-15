//! The host-operation fence shared by deployment and restart.
//!
//! `claim.lock` serializes marker checks; the `active` markers name the one
//! owning transaction. A marker is never reclaimed automatically: its contents
//! or an accompanying terminal status do not authorize removal.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::fsutil::{fsync_dir, mkdir_durable};
use crate::ids::TransactionId;
use crate::target::Target;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FencePaths {
    pub deploy_dir: PathBuf,
    pub deploy_active: PathBuf,
    pub restart_dir: PathBuf,
    pub restart_active: PathBuf,
    /// Held non-blocking by whichever helper is activating.
    pub activate_lock: PathBuf,
    /// Held blocking around every marker check or change.
    pub claim_lock: PathBuf,
}

impl FencePaths {
    #[must_use]
    pub fn for_target(target: &Target) -> Self {
        let deploy_dir = target.deploy_dir();
        let restart_dir = target.restart_dir();
        Self {
            deploy_active: deploy_dir.join("active"),
            activate_lock: deploy_dir.join("activate.lock"),
            claim_lock: deploy_dir.join("claim.lock"),
            restart_active: restart_dir.join("active"),
            deploy_dir,
            restart_dir,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOwner {
    None,
    Owner(String),
    /// A marker exists but is not a regular file with readable contents.
    Unreadable,
}

impl ClaimOwner {
    #[must_use]
    pub fn read(path: &Path) -> Self {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::None,
            Err(_) => return Self::Unreadable,
            Ok(metadata) if !metadata.is_file() => return Self::Unreadable,
            Ok(_) => {}
        }
        match fs::read_to_string(path) {
            Ok(text) if !text.trim().is_empty() => Self::Owner(text.trim().to_owned()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::None,
            Ok(_) | Err(_) => Self::Unreadable,
        }
    }

    #[must_use]
    pub fn describe(&self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Owner(owner) => Some(owner.clone()),
            Self::Unreadable => Some("<unreadable-claim>".to_owned()),
        }
    }

    #[must_use]
    pub fn is_owned_by(&self, transaction: &TransactionId) -> bool {
        matches!(self, Self::Owner(owner) if owner == transaction.as_str())
    }
}

#[derive(Debug)]
pub enum ClaimError {
    /// Another deployment or restart holds a marker.
    Concurrent(String),
    /// Failed before any marker was created; nothing is held.
    Acquisition(String),
    /// The marker may exist. It is retained for operator inspection.
    Ambiguous(String),
}

fn lock_claims(claim_lock: &Path) -> io::Result<File> {
    if let Some(parent) = claim_lock.parent() {
        mkdir_durable(parent, 0o700)?;
    }
    let lock = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(claim_lock)?;
    lock.lock()?;
    Ok(lock)
}

pub fn claim_restart(paths: &FencePaths, transaction: &TransactionId) -> Result<(), ClaimError> {
    let acquisition = |error: &io::Error| {
        ClaimError::Acquisition(format!(
            "could not acquire the launchd operation claim: {error}"
        ))
    };
    mkdir_durable(&paths.restart_dir, 0o700).map_err(|error| acquisition(&error))?;
    fs::set_permissions(
        &paths.restart_dir,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .map_err(|error| acquisition(&error))?;
    let _lock = lock_claims(&paths.claim_lock).map_err(|error| acquisition(&error))?;

    let deploy_owner = ClaimOwner::read(&paths.deploy_active);
    if deploy_owner != ClaimOwner::None || paths.deploy_active.exists() {
        return Err(ClaimError::Concurrent(format!(
            "another launchd deployment ({}) is active or needs recovery. \
             Run './dev.py prod status'; remove the deploy marker only after confirming no helper is running.",
            deploy_owner.describe().unwrap_or_else(|| "unknown".to_owned())
        )));
    }
    let restart_owner = ClaimOwner::read(&paths.restart_active);
    if restart_owner != ClaimOwner::None || paths.restart_active.exists() {
        return Err(ClaimError::Concurrent(format!(
            "another launchd restart ({}) is active or needs recovery. \
             Run './dev.py prod status'; remove the restart marker only after confirming no helper is running.",
            restart_owner.describe().unwrap_or_else(|| "unknown".to_owned())
        )));
    }
    let mut marker = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&paths.restart_active)
    {
        Ok(marker) => marker,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(ClaimError::Concurrent(
                "another launchd restart (unknown) acquired the claim concurrently. \
                 Run './dev.py prod status'; remove the restart marker only after confirming no helper is running."
                    .to_owned(),
            ));
        }
        Err(error) => return Err(acquisition(&error)),
    };
    let ambiguous = |error: &io::Error| {
        ClaimError::Ambiguous(format!(
            "the restart marker may exist but could not be made durable: {error}"
        ))
    };
    marker
        .write_all(format!("{transaction}\n").as_bytes())
        .and_then(|()| marker.sync_all())
        .map_err(|error| ambiguous(&error))?;
    fsync_dir(&paths.restart_dir).map_err(|error| ambiguous(&error))
}

/// Remove the restart marker only if `transaction` owns it.
pub fn release_restart_claim(
    active: &Path,
    claim_lock: &Path,
    transaction: &TransactionId,
) -> io::Result<bool> {
    let _lock = lock_claims(claim_lock)?;
    if !ClaimOwner::read(active).is_owned_by(transaction) {
        return Ok(false);
    }
    match fs::remove_file(active) {
        Ok(()) => {
            if let Some(parent) = active.parent() {
                fsync_dir(parent)?;
            }
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[allow(clippy::pedantic)]
mod tests {
    use std::fs;

    use super::*;
    use crate::testing::World;

    fn paths(world: &World) -> FencePaths {
        FencePaths::for_target(&world.target)
    }

    fn id(value: &str) -> TransactionId {
        TransactionId::parse(value).unwrap()
    }

    #[test]
    fn deploy_and_restart_claims_exclude_each_other() {
        let world = World::installed();
        let paths = paths(&world);
        claim_restart(&paths, &id("restart-one")).unwrap();
        fs::create_dir_all(&paths.deploy_dir).unwrap();
        assert_eq!(
            fs::read_to_string(&paths.restart_active).unwrap(),
            "restart-one\n"
        );
        assert!(
            matches!(claim_restart(&paths, &id("restart-two")), Err(ClaimError::Concurrent(message)) if message.contains("restart-one"))
        );
        assert!(release_restart_claim(
            &paths.restart_active,
            &paths.claim_lock,
            &id("restart-one")
        )
        .unwrap());

        fs::write(&paths.deploy_active, "deploy-one\n").unwrap();
        let error = claim_restart(&paths, &id("restart-three")).unwrap_err();
        assert!(
            matches!(&error, ClaimError::Concurrent(message) if message.contains("deploy-one")),
            "{error:?}"
        );
        assert!(!paths.restart_active.exists());
        assert_eq!(
            fs::read_to_string(&paths.deploy_active).unwrap(),
            "deploy-one\n"
        );
    }

    #[test]
    fn a_marker_is_never_reclaimed_even_when_its_transaction_is_terminal() {
        let world = World::installed();
        let paths = paths(&world);
        let manifest = world.manifest();
        assert_eq!(
            fs::read_to_string(&paths.restart_active).unwrap().trim(),
            manifest.transaction_id.as_str()
        );
        let mut status = world.status(&manifest);
        status.state = crate::status::RestartState::Committed;
        crate::status::write_status(&manifest.status_path, &status).unwrap();
        assert!(matches!(
            claim_restart(&paths, &id("next")),
            Err(ClaimError::Concurrent(_))
        ));
        assert!(paths.restart_active.exists());
    }

    #[test]
    fn unreadable_markers_block_and_are_described() {
        let world = World::installed();
        let paths = paths(&world);
        fs::create_dir_all(&paths.deploy_dir).unwrap();
        fs::create_dir(&paths.deploy_active).unwrap();
        assert_eq!(
            ClaimOwner::read(&paths.deploy_active),
            ClaimOwner::Unreadable
        );
        assert!(
            matches!(claim_restart(&paths, &id("x")), Err(ClaimError::Concurrent(message)) if message.contains("<unreadable-claim>"))
        );

        fs::remove_dir(&paths.deploy_active).unwrap();
        fs::write(&paths.deploy_active, "  \n").unwrap();
        assert_eq!(
            ClaimOwner::read(&paths.deploy_active),
            ClaimOwner::Unreadable
        );
        fs::remove_file(&paths.deploy_active).unwrap();
        std::os::unix::fs::symlink("/nonexistent", &paths.deploy_active).unwrap();
        assert_eq!(
            ClaimOwner::read(&paths.deploy_active),
            ClaimOwner::Unreadable
        );
    }

    #[test]
    fn a_claim_lock_failure_holds_nothing() {
        let world = World::installed();
        let paths = paths(&world);
        fs::create_dir_all(&paths.claim_lock).unwrap();
        assert!(
            matches!(claim_restart(&paths, &id("x")), Err(ClaimError::Acquisition(message)) if message.contains("could not acquire"))
        );
        assert!(!paths.restart_active.exists());
    }
}
