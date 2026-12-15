use std::fs;
use std::path::{Path, PathBuf};

use phoenix_db::project_root_capture::DirectoryIdentity;

use crate::db::{Database, ProjectCompositionParentBinding};

#[derive(Debug)]
pub(crate) struct ReadyParent {
    pub(crate) path: PathBuf,
    pub(crate) identity: DirectoryIdentity,
}

/// Reads and verifies the startup-established parent binding without creating or reserving it.
pub(crate) async fn verified_ready_binding(
    db: &Database,
    runtime_home: &Path,
) -> Result<ReadyParent, String> {
    let home_metadata = fs::symlink_metadata(runtime_home).map_err(|error| error.to_string())?;
    if !home_metadata.file_type().is_dir() {
        return Err("Phoenix runtime home is not a real directory".into());
    }
    let parent = runtime_home.join("owned-project-workspaces-v2");
    let binding = db
        .project_composition_parent_binding()
        .await
        .map_err(|error| error.to_string())?
        .ok_or("composition parent has not been initialized at startup")?;
    verify_ready_binding(&parent, binding)
}

/// Initializes or verifies the durable composition parent without holding a database write
/// transaction across filesystem operations.
///
/// The persisted identity detects replacement between boots, but this is not an atomic filesystem
/// lock and does not defend against a malicious same-UID process changing the parent between
/// checks. Filesystem consumers still need their own no-follow and opened-directory checks.
pub(crate) async fn initialize(db: &Database, runtime_home: &Path) -> Result<ReadyParent, String> {
    let home_metadata = fs::symlink_metadata(runtime_home).map_err(|error| error.to_string())?;
    if !home_metadata.file_type().is_dir() {
        return Err("Phoenix runtime home is not a real directory".into());
    }
    let parent = runtime_home.join("owned-project-workspaces-v2");
    let parent_text = parent
        .to_str()
        .ok_or("composition parent path is not UTF-8")?;

    let binding = match db
        .project_composition_parent_binding()
        .await
        .map_err(|error| error.to_string())?
    {
        Some(binding) => binding,
        None => {
            if !db
                .reserve_project_composition_parent(parent_text)
                .await
                .map_err(|error| error.to_string())?
            {
                return fail_closed(db, &parent).await;
            }
            // Reservation commits before mkdir. An existing entry is never adopted as owned.
            fs::create_dir(&parent).map_err(|error| {
                format!(
                    "could not create reserved composition parent at {} (existing paths are not adopted): {error}",
                    parent.display()
                )
            })?;
            let identity = super::project_workspace_composition::parent_identity(&parent)?;
            db.bind_project_composition_parent(
                parent_text,
                &identity.device,
                &identity.file,
                &identity.birth,
            )
            .await
            .map_err(|error| error.to_string())?;
            db.project_composition_parent_binding()
                .await
                .map_err(|error| error.to_string())?
                .ok_or("composition parent binding disappeared after finalization")?
        }
    };
    verify_ready_binding(&parent, binding)
}

async fn fail_closed(db: &Database, parent: &Path) -> Result<ReadyParent, String> {
    let binding = db
        .project_composition_parent_binding()
        .await
        .map_err(|error| error.to_string())?
        .ok_or("composition parent reservation disappeared")?;
    verify_ready_binding(parent, binding)
}

pub(crate) fn is_allowed_parent(runtime_home: &Path, parent: &Path, allow_legacy: bool) -> bool {
    parent == runtime_home.join("owned-project-workspaces-v2")
        || (allow_legacy && parent == runtime_home.join("owned-project-workspaces"))
}

fn verify_ready_binding(
    expected_path: &Path,
    binding: ProjectCompositionParentBinding,
) -> Result<ReadyParent, String> {
    if Path::new(&binding.parent_path) != expected_path {
        return Err("composition parent path differs from persisted reservation".into());
    }
    let (Some(device), Some(file), Some(birth)) = (binding.device, binding.file, binding.birth)
    else {
        return Err("composition parent reservation is incomplete; refusing adoption".into());
    };
    let identity = super::project_workspace_composition::parent_identity(expected_path)?;
    if identity
        != (DirectoryIdentity {
            device,
            file,
            birth,
        })
    {
        return Err("owned composition parent physical identity changed".into());
    }
    Ok(ReadyParent {
        path: expected_path.to_path_buf(),
        identity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn verified_lookup_never_bootstraps_an_uninitialized_parent() {
        let home = tempdir().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        assert!(verified_ready_binding(&db, home.path()).await.is_err());
        assert!(!home.path().join("owned-project-workspaces-v2").exists());
        assert!(db
            .project_composition_parent_binding()
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn legacy_directory_coexists_but_is_never_adopted_by_v2_binding() {
        let home = tempdir().unwrap();
        let legacy = home.path().join("owned-project-workspaces");
        fs::create_dir(&legacy).unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let ready = initialize(&db, home.path()).await.unwrap();
        assert_eq!(ready.path, home.path().join("owned-project-workspaces-v2"));
        assert!(legacy.is_dir());
        assert!(is_allowed_parent(home.path(), &legacy, true));
        assert!(!is_allowed_parent(home.path(), &legacy, false));
        let outside = home.path().join("owned-project-workspaces-v2-extra");
        assert!(!is_allowed_parent(home.path(), &outside, true));
    }

    #[tokio::test]
    async fn initial_parent_creation_is_bound_and_reopened_by_identity() {
        let home = tempdir().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let ready = initialize(&db, home.path()).await.unwrap();
        assert_eq!(ready.path, home.path().join("owned-project-workspaces-v2"));
        assert_eq!(
            initialize(&db, home.path()).await.unwrap().identity,
            ready.identity
        );
        assert_eq!(
            verified_ready_binding(&db, home.path())
                .await
                .unwrap()
                .identity,
            ready.identity
        );
    }

    #[tokio::test]
    async fn persisted_ready_parent_is_verified_after_database_restart() {
        let home = tempdir().unwrap();
        let database_dir = tempdir().unwrap();
        let database_path = database_dir.path().join("composition.sqlite");
        let db = Database::open_migrated_for_test(database_path.to_str().unwrap())
            .await
            .unwrap();
        let first = initialize(&db, home.path()).await.unwrap();
        drop(db);

        let reopened = Database::open(database_path.to_str().unwrap())
            .await
            .unwrap();
        let second = initialize(&reopened, home.path()).await.unwrap();
        assert_eq!(second.path, first.path);
        assert_eq!(second.identity, first.identity);
    }

    #[tokio::test]
    async fn an_unwitnessed_existing_parent_is_not_adopted() {
        let home = tempdir().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let parent = home.path().join("owned-project-workspaces-v2");
        fs::create_dir(&parent).unwrap();
        let error = initialize(&db, home.path()).await.unwrap_err();
        assert!(error.contains("existing paths are not adopted"));
        assert!(db
            .project_composition_parent_binding()
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn interruption_after_reservation_fails_closed() {
        let home = tempdir().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let parent = home.path().join("owned-project-workspaces-v2");
        db.reserve_project_composition_parent(parent.to_str().unwrap())
            .await
            .unwrap();
        fs::create_dir(&parent).unwrap();
        let error = initialize(&db, home.path()).await.unwrap_err();
        assert!(error.contains("reservation is incomplete; refusing adoption"));
        assert!(parent.is_dir());
    }

    #[tokio::test]
    async fn replacement_of_a_ready_parent_fails_closed() {
        let home = tempdir().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let ready = initialize(&db, home.path()).await.unwrap();
        fs::remove_dir(&ready.path).unwrap();
        fs::create_dir(&ready.path).unwrap();
        assert!(initialize(&db, home.path()).await.is_err());
    }
}
