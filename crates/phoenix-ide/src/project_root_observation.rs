use std::path::{Path, PathBuf};
use std::process::Command;

use phoenix_db::{ProjectBlueprint, ProjectRootKind};

/// An observation is not authority to create or mutate a workspace.
#[derive(Debug, PartialEq, Eq)]
pub enum RootObservation {
    GitCheckout { root: PathBuf },
    DirectoryInsideCheckout { checkout_root: PathBuf },
    NonGitDirectory,
    Error(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct ObservedRoot {
    pub configured_kind: ProjectRootKind,
    pub configured_location: String,
    pub observation: RootObservation,
}

/// Inspect each saved root independently, preserving its configured kind and order.
#[must_use]
pub fn observe_blueprint(project: &ProjectBlueprint) -> Vec<ObservedRoot> {
    project
        .roots
        .iter()
        .map(|root| ObservedRoot {
            configured_kind: root.kind,
            configured_location: root.location.clone(),
            observation: inspect(Path::new(&root.location)).unwrap_or_else(RootObservation::Error),
        })
        .collect()
}

fn inspect(path: &Path) -> Result<RootObservation, String> {
    inspect_with_command(path, phoenix_core::git::command())
}

fn inspect_with_command(path: &Path, mut command: Command) -> Result<RootObservation, String> {
    if !path.is_absolute() {
        return Err("root location is not absolute".into());
    }
    let resolved = std::fs::canonicalize(path).map_err(|e| format!("resolve root: {e}"))?;
    if !std::fs::metadata(&resolved)
        .map_err(|e| format!("inspect root: {e}"))?
        .is_dir()
    {
        return Err("root is not a directory".into());
    }
    std::fs::read_dir(&resolved).map_err(|e| format!("read root directory: {e}"))?;
    let explicit_git_keys: Vec<_> = command
        .get_envs()
        .map(|(key, _)| key.to_os_string())
        .filter(|key| key.as_encoded_bytes().starts_with(b"GIT_"))
        .collect();
    for key in explicit_git_keys {
        command.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    command
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_CONFIG_SYSTEM", null)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C");
    let output = command
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(&resolved)
        .output()
        .map_err(|e| format!("run git: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("not a git repository") && !has_git_marker(&resolved)? {
            return Ok(RootObservation::NonGitDirectory);
        }
        return Err(format!("git inspection failed: {}", stderr.trim()));
    }
    let bytes = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    if bytes.is_empty() {
        return Err("git returned an empty checkout root".into());
    }
    #[cfg(unix)]
    let checkout = {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
    };
    #[cfg(not(unix))]
    let checkout = PathBuf::from(std::str::from_utf8(bytes).map_err(|e| e.to_string())?);
    let checkout = std::fs::canonicalize(checkout).map_err(|e| format!("resolve checkout: {e}"))?;
    if !resolved.starts_with(&checkout) {
        return Err("git reported a checkout outside the inspected path".into());
    }
    if resolved == checkout {
        Ok(RootObservation::GitCheckout { root: checkout })
    } else {
        Ok(RootObservation::DirectoryInsideCheckout {
            checkout_root: checkout,
        })
    }
}

fn has_git_marker(path: &Path) -> Result<bool, String> {
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor.join(".git")) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("inspect Git marker: {e}")),
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_db::{Database, ProjectBlueprintRoot};

    #[tokio::test]
    async fn saved_reopened_roots_are_observed_without_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        let folder = temp.path().join("folder");
        std::fs::create_dir(&checkout).unwrap();
        std::fs::create_dir(&folder).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        std::fs::write(checkout.join("kept"), "checkout bytes").unwrap();
        std::fs::write(folder.join("kept"), "folder bytes").unwrap();
        let dbpath = temp.path().join("projects.db");
        let db = Database::open_migrated_for_test(dbpath.to_str().unwrap())
            .await
            .unwrap();
        let roots = vec![
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: checkout.to_str().unwrap().into(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: folder.to_str().unwrap().into(),
            },
        ];
        db.insert_project_blueprint("id", "Project", &roots)
            .await
            .unwrap();
        drop(db);
        let db = Database::open_migrated_for_test(dbpath.to_str().unwrap())
            .await
            .unwrap();
        let saved = db.get_project_blueprint("id").await.unwrap().unwrap();
        let observed = observe_blueprint(&saved);
        assert_eq!(observed.len(), 2);
        assert_eq!(
            observed[0].observation,
            RootObservation::GitCheckout {
                root: checkout.canonicalize().unwrap()
            }
        );
        assert_eq!(observed[1].observation, RootObservation::NonGitDirectory);
        assert_eq!(
            std::fs::read_to_string(checkout.join("kept")).unwrap(),
            "checkout bytes"
        );
        assert_eq!(
            std::fs::read_to_string(folder.join("kept")).unwrap(),
            "folder bytes"
        );
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        let mut poisoned = phoenix_core::git::command();
        poisoned.env("GIT_DIR", checkout.join(".git"));
        poisoned.env("GIT_WORK_TREE", &checkout);
        poisoned.env("GIT_CONFIG_COUNT", "1");
        poisoned.env("GIT_CONFIG_KEY_0", "core.bare");
        poisoned.env("GIT_CONFIG_VALUE_0", "true");
        assert_eq!(
            inspect_with_command(&folder, poisoned).unwrap(),
            RootObservation::NonGitDirectory
        );
    }

    #[test]
    fn negative_observations_remain_distinct() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        let nested = checkout.join("nested");
        std::fs::create_dir(&nested).unwrap();
        assert_eq!(
            inspect(&nested).unwrap(),
            RootObservation::DirectoryInsideCheckout {
                checkout_root: checkout.canonicalize().unwrap()
            }
        );
        assert!(inspect(&temp.path().join("missing")).is_err());
        let file = temp.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(inspect(&file).is_err());
        assert!(inspect(Path::new("relative")).is_err());
        assert!(
            inspect_with_command(&checkout, Command::new(temp.path().join("missing-git"))).is_err()
        );
        let broken = temp.path().join("broken");
        std::fs::create_dir(&broken).unwrap();
        std::fs::write(broken.join(".git"), "gitdir: /missing/invalid\n").unwrap();
        assert!(inspect(&broken).is_err());
    }
}
