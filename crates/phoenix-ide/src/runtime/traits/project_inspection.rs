use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
use phoenix_db::project_root_observation::verify_inspection_mount;
use phoenix_db::project_root_observation::{checkout_registration, CheckoutIdentity};

use super::super::RuntimeManager;

const REFUSED: &str = "Project inspection refused: protected or unverifiable checkout";

type Witness = (u64, u64);

fn witness(metadata: &fs::Metadata) -> Witness {
    (metadata.dev(), metadata.ino())
}

// Resolve existing ancestors of a not-yet-created sink; do not treat a dangling
// symlink or inaccessible path as an absent sink.
fn resolve(path: &Path) -> Result<(PathBuf, bool), String> {
    let absolute = std::path::absolute(path).map_err(|_| REFUSED)?;
    if absolute
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return Err(REFUSED.into());
    }
    let mut suffix = Vec::new();
    for ancestor in absolute.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let mut real = fs::canonicalize(ancestor).map_err(|_| REFUSED)?;
                for leaf in suffix.iter().rev() {
                    real.push(leaf);
                }
                return Ok((real, suffix.is_empty()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                suffix.push(ancestor.file_name().ok_or(REFUSED)?);
            }
            Err(_) => return Err(REFUSED.into()),
        }
    }
    Err(REFUSED.into())
}

struct CheckoutBoundary<'a> {
    root: &'a Path,
    ancestors: Vec<Witness>,
}

impl<'a> CheckoutBoundary<'a> {
    fn new(root: &'a Path) -> Result<Self, String> {
        if fs::canonicalize(root).map_err(|_| REFUSED)? != root {
            return Err(REFUSED.into());
        }
        let ancestors = root
            .ancestors()
            .map(|path| fs::metadata(path).map(|m| witness(&m)).map_err(|_| REFUSED))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { root, ancestors })
    }

    fn overlaps(&self, protected: &Path) -> Result<bool, String> {
        let (real, exists) = resolve(protected)?;
        if real.starts_with(self.root) || self.root.starts_with(&real) {
            return Ok(true);
        }
        if exists
            && self
                .ancestors
                .contains(&witness(&fs::metadata(&real).map_err(|_| REFUSED)?))
        {
            return Ok(true);
        }
        for parent in real.ancestors().skip(1) {
            match fs::metadata(parent) {
                Ok(metadata) if witness(&metadata) == self.ancestors[0] => return Ok(true),
                Ok(_) => {}
                Err(error) if !exists && error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(REFUSED.into()),
            }
        }
        Ok(false)
    }

    fn exclude(&self, path: &Path) -> Result<Option<Witness>, String> {
        // Also protect the configured spelling when the sink itself is a symlink.
        if path.starts_with(self.root) || self.root.starts_with(path) || self.overlaps(path)? {
            return Err(REFUSED.into());
        }
        let (real, exists) = resolve(path)?;
        exists
            .then(|| {
                fs::metadata(real)
                    .map(|m| witness(&m))
                    .map_err(|_| REFUSED.into())
            })
            .transpose()
    }

    fn exclude_git(&self, path: &Path) -> Result<Option<Witness>, String> {
        // A proper hidden descendant is unreachable by both inspection operations.
        if path.strip_prefix(self.root).is_ok_and(|relative| {
            relative
                .components()
                .any(|part| part.as_os_str().as_encoded_bytes().starts_with(b"."))
        }) {
            return Ok(Some(witness(&fs::metadata(path).map_err(|_| REFUSED)?)));
        }
        self.exclude(path)
    }
}

fn protected_runtime_paths(
    env: &phoenix_core::runtime_env::PhoenixRuntimeEnvironment,
    live_db: Option<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    let mut protected = vec![
        env.phoenix_home(),
        env.data_dir().to_owned(),
        env.attachments_dir(),
        env.codex_home().to_owned(),
        env.tmp_root().to_owned(),
        env.prod_log_path(),
        env.chromium_cache_dir(),
        env.user_config_path().map_err(|_| REFUSED)?,
    ];
    for db in std::iter::once(env.db_path()).chain(live_db) {
        for extension in ["-wal", "-shm", "-journal"] {
            let mut sidecar = db.as_os_str().to_owned();
            sidecar.push(extension);
            protected.push(PathBuf::from(sidecar));
        }
        protected.push(db);
    }
    let logs = crate::logging::process_log_config();
    for path in [&logs.file, &logs.fatal_file].into_iter().flatten() {
        let absolute = std::path::absolute(path).map_err(|_| REFUSED)?;
        // Protect the namespace for rotation and fatal diagnostic temporaries.
        protected.push(absolute.parent().ok_or(REFUSED)?.to_owned());
        protected.push(absolute);
    }
    Ok(protected)
}

type CapturedRoot = (String, Option<String>, Option<String>, Option<String>);
type ManagedCheckout = (String, String, String, String);

async fn managed_inspection_layout(
    manager: &RuntimeManager,
    request: &str,
    has_managed_workspace: bool,
) -> Result<(Vec<ManagedCheckout>, bool), String> {
    let settled_checkouts: Vec<ManagedCheckout> = if has_managed_workspace {
        sqlx::query_as(
            "SELECT r.resource_identity, e.checkout_identity, e.registration_identity, e.common_identity \
             FROM product_creation_project_root_starts s JOIN product_creation_resource_reservations r \
             ON r.id=s.reservation_id AND r.request_id=s.request_id AND r.status='present' \
             JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id \
             WHERE s.request_id=?1 ORDER BY s.ordinal",
        )
        .bind(request)
        .fetch_all(manager.db().pool())
        .await
        .map_err(|_| REFUSED)?
    } else {
        Vec::new()
    };
    let checkout_is_root = if has_managed_workspace {
        manager
            .db()
            .parent_first_checkout_is_root(request)
            .await
            .map_err(|_| REFUSED)?
    } else {
        false
    };
    Ok((settled_checkouts, checkout_is_root))
}

pub(super) async fn check(
    manager: &RuntimeManager,
    request: &str,
    root: &Path,
    managed_workspace: Option<&Path>,
) -> Result<Vec<Witness>, String> {
    let source: Vec<CapturedRoot> = sqlx::query_as(
        "SELECT resolved_path, checkout_identity, git_dir_identity, common_dir_identity \
         FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal",
    )
    .bind(request)
    .fetch_all(manager.db().pool())
    .await
    .map_err(|_| REFUSED)?;
    if source.is_empty() {
        return Err(REFUSED.into());
    }
    let (settled_checkouts, checkout_is_root) =
        managed_inspection_layout(manager, request, managed_workspace.is_some()).await?;
    let parent = manager.db().project_custody_parent().map(Path::to_owned);
    let workspace = managed_workspace.map(Path::to_owned);
    let env = manager.project_inspection_env.clone();
    let database = manager.db().path();
    let live_db = (!database.is_empty()).then(|| PathBuf::from(database));
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        verify_inspection_mount(&root).map_err(|_| REFUSED)?;
        let boundary = CheckoutBoundary::new(&root)?;
        let mut denied = Vec::new();
        for path in protected_runtime_paths(&env, live_db)? {
            denied.extend(boundary.exclude(&path)?);
        }
        match workspace {
            Some(workspace)
                if (if checkout_is_root {
                    root == workspace
                } else {
                    root.parent() == Some(workspace.as_path())
                }) && settled_checkouts
                    .iter()
                    .any(|(path, ..)| Path::new(path) == root) =>
            {
                if let Some(parent) = parent {
                    if boundary.overlaps(&parent)? && workspace.parent() != Some(parent.as_path()) {
                        return Err(REFUSED.into());
                    }
                }
            }
            Some(_) => return Err(REFUSED.into()),
            None => denied.extend(boundary.exclude(&parent.ok_or(REFUSED)?)?),
        }
        for (path, checkout, git, common) in source {
            match (checkout, git, common) {
                (Some(checkout), Some(git_dir), Some(common_dir)) => {
                    let expected = CheckoutIdentity {
                        checkout,
                        git_dir,
                        common_dir,
                    };
                    let (identity, paths) =
                        checkout_registration(Path::new(&path)).map_err(|_| REFUSED)?;
                    if identity != expected {
                        return Err(REFUSED.into());
                    }
                    for path in paths {
                        denied.extend(boundary.exclude_git(&path)?);
                    }
                }
                (None, None, None) => denied.extend(boundary.exclude(Path::new(&path))?),
                _ => return Err(REFUSED.into()),
            }
        }
        for (path, checkout, registration, common) in settled_checkouts {
            let (identity, paths) = checkout_registration(Path::new(&path)).map_err(|_| REFUSED)?;
            // The recorded registration also has a fingerprint, checked by the workspace resolver.
            if identity.checkout != checkout
                || identity.common_dir != common
                || !registration
                    .strip_prefix(&identity.git_dir)
                    .is_some_and(|suffix| suffix.starts_with(':'))
            {
                return Err(REFUSED.into());
            }
            for path in paths {
                denied.extend(boundary.exclude_git(&path)?);
            }
        }
        denied.sort_unstable();
        denied.dedup();
        Ok(denied)
    })
    .await
    .map_err(|_| REFUSED)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_visible_git_custody_and_private_sink_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let root = parent.join("checkout");
        let hidden = root.join(".git");
        let visible = root.join("visible-admin");
        fs::create_dir_all(&hidden).unwrap();
        fs::create_dir(&visible).unwrap();
        let boundary = CheckoutBoundary::new(&root).unwrap();
        assert!(boundary.exclude_git(&visible).is_err());
        assert!(boundary.exclude_git(&hidden).unwrap().is_some());
        assert!(boundary.exclude(&parent).is_err());
        let alias = parent.join("log-alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        assert!(boundary.exclude(&alias.join("future.log")).is_err());
        assert!(boundary.exclude(&root.join("future.db-wal")).is_err());
        assert!(boundary.exclude(&parent.join("independent.db")).is_ok());
    }
}
