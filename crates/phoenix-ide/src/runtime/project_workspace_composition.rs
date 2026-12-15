use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use fs2::FileExt;
use sha2::Digest as _;

use crate::db::project_root_capture::DirectoryIdentity;
use crate::db::ProjectCompositionAuthority;

pub(super) fn parent_identity(parent: &Path) -> Result<DirectoryIdentity, String> {
    let metadata = fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
    if !metadata.file_type().is_dir() {
        return Err("owned composition parent is not a real directory".into());
    }
    DirectoryIdentity::observe(parent).map_err(|e| e.to_string())
}

pub(super) fn acquire_workspace_lock(parent: &Path, destination: &Path) -> Result<File, String> {
    let mut hash = sha2::Sha256::new();
    hash.update(destination.as_os_str().as_encoded_bytes());
    let lock_hash = hash
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            use std::fmt::Write as _;
            let _ = write!(output, "{byte:02x}");
            output
        });
    let lock_name = format!(".workspace-{lock_hash}.lock");
    let lock_path = parent.join(lock_name);
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&lock_path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("workspace lock is not a regular file".into());
    }
    file.lock_exclusive().map_err(|e| e.to_string())?;
    Ok(file)
}

fn stage_path(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
) -> Result<(PathBuf, String), String> {
    if parent_identity(parent)? != authority.parent_identity {
        return Err("owned composition parent physical identity changed".into());
    }
    let destination = PathBuf::from(&authority.workspace_path);
    if destination.parent() != Some(parent) {
        return Err("composition destination escaped its managed parent".into());
    }
    let leaf = destination
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("composition destination has no valid leaf")?;
    Ok((
        parent.join(format!(".{leaf}.stage-{}", authority.ownership_token)),
        leaf.to_owned(),
    ))
}

fn marker(authority: &ProjectCompositionAuthority) -> String {
    format!(
        "{}\n{}\n{}\n{}\n",
        authority.request_id,
        authority.product_conversation_id,
        authority.plan_fingerprint,
        authority.ownership_token
    )
}

fn create_private_directory(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

pub(super) fn prepare_stage(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
) -> Result<DirectoryIdentity, String> {
    let (stage, leaf) = stage_path(authority, parent)?;
    let destination = parent.join(leaf);
    match fs::symlink_metadata(&destination) {
        Ok(_) => {
            return Err("composition destination exists without a persisted stage identity".into())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    match create_private_directory(&stage) {
        Ok(()) => {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut owner = options
                .open(stage.join(".phoenix-owner"))
                .map_err(|e| e.to_string())?;
            owner
                .write_all(marker(authority).as_bytes())
                .map_err(|e| e.to_string())?;
            owner.sync_all().map_err(|e| e.to_string())?;
            File::open(&stage)
                .and_then(|f| f.sync_all())
                .map_err(|e| e.to_string())?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err("composition stage exists without a persisted stage identity".into());
        }
        Err(error) => return Err(error.to_string()),
    }
    verify_owned_empty_directory(&stage, authority)?;
    DirectoryIdentity::observe(&stage).map_err(|e| e.to_string())
}

fn verify_owned_empty_directory(
    path: &Path,
    authority: &ProjectCompositionAuthority,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.file_type().is_dir() {
        return Err("composition stage is not a real directory".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("composition stage permissions are not private".into());
        }
    }
    let marker_path = path.join(".phoenix-owner");
    let marker_metadata = fs::symlink_metadata(&marker_path).map_err(|e| e.to_string())?;
    if !marker_metadata.file_type().is_file() {
        return Err("composition owner marker is not a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if marker_metadata.permissions().mode() & 0o077 != 0 {
            return Err("composition owner marker permissions are not private".into());
        }
    }
    let actual = fs::read_to_string(marker_path).map_err(|e| e.to_string())?;
    if actual != marker(authority) {
        return Err("composition owner marker does not match persisted authority".into());
    }
    let entries = fs::read_dir(path)
        .map_err(|e| e.to_string())?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    if entries
        .iter()
        .any(|entry| entry.file_name() != ".phoenix-owner")
    {
        return Err("composition stage contains an unowned entry".into());
    }
    Ok(())
}

pub(super) fn install(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    persisted_stage_identity: &DirectoryIdentity,
    mut authorize: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    let (stage, leaf) = stage_path(authority, parent)?;
    let destination = parent.join(&leaf);
    match fs::symlink_metadata(&destination) {
        Ok(metadata) => {
            if !metadata.file_type().is_dir()
                || DirectoryIdentity::observe(&destination).map_err(|e| e.to_string())?
                    != *persisted_stage_identity
            {
                return Err(
                    "composition destination identity does not match the persisted stage claim"
                        .into(),
                );
            }
            verify_owned_empty_directory(&destination, authority)?;
            authorize()?;
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let metadata = fs::symlink_metadata(&stage).map_err(|e| e.to_string())?;
    if !metadata.file_type().is_dir()
        || DirectoryIdentity::observe(&stage).map_err(|e| e.to_string())?
            != *persisted_stage_identity
    {
        return Err("composition stage identity does not match the persisted stage claim".into());
    }
    verify_owned_empty_directory(&stage, authority)?;

    authorize()?;
    let parent_file = File::open(parent).map_err(|e| e.to_string())?;
    let source = CString::new(
        stage
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid stage name")?,
    )
    .map_err(|e| e.to_string())?;
    let destination_name = CString::new(leaf.as_str()).map_err(|e| e.to_string())?;
    // SAFETY: both descriptors refer to the validated parent; names contain no NUL.
    let result = unsafe {
        super::exclusive_rename::renameat_exclusive(
            parent_file.as_raw_fd(),
            source.as_ptr(),
            parent_file.as_raw_fd(),
            destination_name.as_ptr(),
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    parent_file.sync_all().map_err(|e| e.to_string())?;
    let moved = parent.join(leaf);
    if DirectoryIdentity::observe(&moved).map_err(|e| e.to_string())? != *persisted_stage_identity {
        return Err("composition destination identity changed after rename".into());
    }
    verify_owned_empty_directory(&moved, authority)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, ProjectCompositionAuthority) {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("managed");
        fs::create_dir(&parent).unwrap();
        let authority = ProjectCompositionAuthority {
            request_id: "request".into(),
            product_conversation_id:
                phoenix_core::domain::product_conversation::ProductConversationId::parse("product")
                    .unwrap(),
            workspace_path: parent
                .join("product-workspace")
                .to_string_lossy()
                .into_owned(),
            plan_fingerprint: "a".repeat(64),
            ownership_token: "owner-token".into(),
            parent_identity: parent_identity(&parent).unwrap(),
        };
        (temp, authority)
    }

    #[test]
    fn exclusive_occupant_is_never_replaced() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let dest = PathBuf::from(&authority.workspace_path);
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("valuable"), "occupant").unwrap();
        let fake_identity = parent_identity(&dest).unwrap();
        assert!(install(&authority, &parent, &fake_identity, || Ok(())).is_err());
        assert_eq!(
            fs::read_to_string(dest.join("valuable")).unwrap(),
            "occupant"
        );
    }

    #[test]
    fn persisted_stage_identity_allows_replay_and_destination_replay() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let lock = acquire_workspace_lock(&parent, Path::new(&authority.workspace_path)).unwrap();
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        install(&authority, &parent, &stage_identity, || Ok(())).unwrap();
        drop(lock);
        let successor_lock =
            acquire_workspace_lock(&parent, Path::new(&authority.workspace_path)).unwrap();
        install(&authority, &parent, &stage_identity, || Ok(())).unwrap();
        drop(successor_lock);
    }

    #[tokio::test]
    async fn workspace_lock_is_retained_by_blocking_work_after_join_abort() {
        use std::sync::{Arc, Barrier};
        use std::time::Duration;

        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let destination = PathBuf::from(&authority.workspace_path);
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let worker_entered = Arc::clone(&entered);
        let worker_release = Arc::clone(&release);
        let worker_parent = parent.clone();
        let worker_destination = destination.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let _lock = acquire_workspace_lock(&worker_parent, &worker_destination).unwrap();
            worker_entered.wait();
            worker_release.wait();
        });
        let rendezvous = tokio::task::spawn_blocking(move || entered.wait());
        rendezvous.await.unwrap();
        worker.abort();

        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel();
        let contender_parent = parent.clone();
        let contender_destination = destination.clone();
        let contender = tokio::task::spawn_blocking(move || {
            let _lock = acquire_workspace_lock(&contender_parent, &contender_destination).unwrap();
            let _ = acquired_tx.send(());
        });
        assert!(
            phoenix_time::timer::timeout(Duration::from_millis(50), acquired_rx)
                .await
                .is_err()
        );
        let _ = tokio::task::spawn_blocking(move || release.wait()).await;
        phoenix_time::timer::timeout(Duration::from_secs(5), contender)
            .await
            .expect("contender must acquire lock after owner exits")
            .unwrap();
    }

    #[test]
    fn authorization_failure_prevents_no_replace_rename() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let error = install(&authority, &parent, &identity, || {
            Err("claim expired".into())
        })
        .expect_err("stale claim must fence rename");
        assert_eq!(error, "claim expired");
        assert!(parent.join(".product-workspace.stage-owner-token").is_dir());
        assert!(!Path::new(&authority.workspace_path).exists());
    }

    #[test]
    fn replaced_destination_is_not_adopted_on_reopen() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        install(&authority, &parent, &stage_identity, || Ok(())).unwrap();
        let destination = PathBuf::from(&authority.workspace_path);
        fs::remove_file(destination.join(".phoenix-owner")).unwrap();
        fs::remove_dir(&destination).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("unrelated"), "keep").unwrap();

        assert!(install(&authority, &parent, &stage_identity, || Ok(())).is_err());
        assert_eq!(
            fs::read_to_string(destination.join("unrelated")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn cas_first_rename_finishes_after_revocation_without_rechecking_live_claim() {
        use std::sync::{Arc, Barrier};

        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let rendezvous = Arc::new(Barrier::new(2));
        let worker_rendezvous = rendezvous.clone();
        let destination = PathBuf::from(&authority.workspace_path);
        let worker = std::thread::spawn(move || {
            install(&authority, &parent, &identity, || {
                // Reaching this barrier represents the committed authorization CAS.
                worker_rendezvous.wait();
                worker_rendezvous.wait();
                Ok(())
            })
        });
        rendezvous.wait();
        // Revocation is ordered after the CAS but before the filesystem rename.
        rendezvous.wait();
        worker.join().unwrap().unwrap();
        assert!(destination.is_dir());
    }

    #[test]
    fn cancellation_before_authorization_prevents_rename() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let error = install(&authority, &parent, &identity, || {
            Err("claim cancelled before authorization".into())
        })
        .unwrap_err();
        assert_eq!(error, "claim cancelled before authorization");
        assert!(!Path::new(&authority.workspace_path).exists());
    }

    #[test]
    fn marker_alone_cannot_adopt_unclaimed_stage_or_destination() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage = parent.join(".product-workspace.stage-owner-token");
        create_private_directory(&stage).unwrap();
        fs::write(stage.join(".phoenix-owner"), marker(&authority)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                stage.join(".phoenix-owner"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        assert_eq!(
            prepare_stage(&authority, &parent).unwrap_err(),
            "composition stage exists without a persisted stage identity"
        );
        assert!(!Path::new(&authority.workspace_path).exists());

        fs::rename(&stage, &authority.workspace_path).unwrap();
        assert_eq!(
            prepare_stage(&authority, &parent).unwrap_err(),
            "composition destination exists without a persisted stage identity"
        );
        assert!(Path::new(&authority.workspace_path).is_dir());
    }
}
