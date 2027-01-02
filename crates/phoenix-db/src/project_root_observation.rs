use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{ProjectBlueprint, ProjectRootKind};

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

/// A read-only result, not a reservation or permission to provision.
#[derive(Debug, PartialEq, Eq)]
pub struct ValidatedRoot {
    pub configured_kind: ProjectRootKind,
    pub configured_location: String,
    pub resolved_path: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RootDiagnostic {
    pub configured_location: String,
    pub resolved_path: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BlueprintValidationError {
    Empty,
    Root {
        root: RootDiagnostic,
        reason: String,
    },
    Relationship {
        first: RootDiagnostic,
        second: RootDiagnostic,
        reason: String,
    },
}

/// Physical witnesses for the checkout and its per-worktree and common Git directories.
#[derive(Debug, PartialEq, Eq)]
pub struct CheckoutIdentity {
    pub checkout: String,
    pub git_dir: String,
    pub common_dir: String,
}

#[cfg(unix)]
fn git_dir(path: &Path, flag: &str) -> Result<PathBuf, String> {
    use std::os::unix::ffi::OsStringExt;

    let mut command = phoenix_core::git::command();
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["rev-parse", "--path-format=absolute", flag])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(path)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("cannot inspect Git directory".into());
    }
    let mut value = output.stdout;
    if value.pop() != Some(b'\n') {
        return Err("Git directory output is not newline terminated".into());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(value)))
}

/// Resolve the administrative directories of an already verified checkout.
///
/// # Errors
/// Returns an error if either Git administrative directory cannot be resolved.
#[cfg(unix)]
pub fn checkout_metadata_paths(path: &Path) -> Result<[PathBuf; 2], String> {
    let canonical =
        |flag| std::fs::canonicalize(git_dir(path, flag)?).map_err(|error| error.to_string());
    Ok([
        canonical("--absolute-git-dir")?,
        canonical("--git-common-dir")?,
    ])
}

/// Observe an existing checkout without modifying it.
///
/// # Errors
/// Returns an error when identity cannot be determined on this platform.
pub fn checkout_identity(path: &Path) -> Result<CheckoutIdentity, String> {
    #[cfg(unix)]
    {
        observe_checkout(path, false, git_dir).map(|(identity, _)| identity)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err("checkout identity is unavailable on this platform".into())
    }
}

/// Observe canonical Git administrative locations together with their physical witnesses.
///
/// # Errors
/// Returns an error if the checkout or its Git registration cannot be observed.
#[cfg(unix)]
pub fn checkout_registration(path: &Path) -> Result<(CheckoutIdentity, [PathBuf; 2]), String> {
    checkout_registration_with(path, git_dir)
}

/// Observe canonical Git metadata paths and their identities using the supplied Git path probe.
///
/// # Errors
/// Returns an error if a probe or directory identity check fails.
#[cfg(unix)]
pub fn checkout_registration_with(
    path: &Path,
    probe: impl FnMut(&Path, &str) -> Result<PathBuf, String>,
) -> Result<(CheckoutIdentity, [PathBuf; 2]), String> {
    observe_checkout(path, true, probe)
}

#[cfg(unix)]
fn observe_checkout(
    path: &Path,
    canonical_metadata: bool,
    mut probe: impl FnMut(&Path, &str) -> Result<PathBuf, String>,
) -> Result<(CheckoutIdentity, [PathBuf; 2]), String> {
    use std::os::unix::fs::MetadataExt;
    fn witness(path: &Path) -> Result<String, String> {
        let m = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if !m.is_dir() {
            return Err("identity target is not a directory".into());
        }
        Ok(format!("{}:{}", m.dev(), m.ino()))
    }
    if std::fs::canonicalize(path).map_err(|e| e.to_string())? != path {
        return Err("captured checkout path changed".into());
    }
    let metadata = ["--absolute-git-dir", "--git-common-dir"].map(|flag| {
        let metadata = probe(path, flag)?;
        if canonical_metadata {
            std::fs::canonicalize(metadata).map_err(|error| error.to_string())
        } else {
            Ok(metadata)
        }
    });
    let [git_dir, common_dir] = metadata;
    let [git_dir, common_dir] = [git_dir?, common_dir?];
    let identity = CheckoutIdentity {
        checkout: witness(path)?,
        git_dir: witness(&git_dir)?,
        common_dir: witness(&common_dir)?,
    };
    Ok((identity, [git_dir, common_dir]))
}

/// Verify a captured checkout before consulting its Git metadata.
///
/// # Errors
/// Returns an error when identity is unavailable or has changed.
pub fn verify_checkout_identity(path: &Path, expected: &CheckoutIdentity) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if format!("{}:{}", metadata.dev(), metadata.ino()) != expected.checkout {
            return Err("Project checkout identity changed".into());
        }
    }
    if checkout_identity(path)? != *expected {
        return Err("Project checkout identity changed".into());
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn directory_identity(path: &Path) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !m.is_dir() || std::fs::canonicalize(path).map_err(|e| e.to_string())? != path {
        return Err("directory is redirected".into());
    }
    Ok(format!("{}:{}", m.dev(), m.ino()))
}
#[cfg(not(unix))]
pub(crate) fn directory_identity(_path: &Path) -> Result<String, String> {
    Err("directory identity unavailable".into())
}

type CapturedRoot = (
    String,
    String,
    String,
    Option<CheckoutIdentity>,
    Option<String>,
);

/// Ordered root capture issued only after filesystem validation.
#[derive(Debug)]
pub struct ValidatedProjectCapture {
    roots: Vec<CapturedRoot>,
}

impl ValidatedProjectCapture {
    pub(crate) fn roots(&self) -> &[CapturedRoot] {
        &self.roots
    }

    pub(crate) fn verify_current(&self) -> Result<(), String> {
        for (kind, _, resolved, checkout, directory) in &self.roots {
            let path = Path::new(resolved);
            match (kind.as_str(), checkout, directory) {
                ("git_checkout", Some(expected), None) => verify_checkout_identity(path, expected)?,
                ("directory", None, Some(expected)) if directory_identity(path)? == *expected => {}
                _ => return Err("Project root identity changed or is incomplete".into()),
            }
        }
        Ok(())
    }
}

/// Validate and capture paths without lossy conversion.
///
/// # Errors
/// Returns an error when validation fails or a resolved path is not UTF-8.
pub fn validate_project_capture(
    project: &ProjectBlueprint,
) -> Result<ValidatedProjectCapture, String> {
    let roots = validate_blueprint(project).map_err(|error| format!("{error:?}"))?;
    let roots = roots
        .into_iter()
        .map(|root| {
            let resolved = root
                .resolved_path
                .to_str()
                .ok_or_else(|| "resolved Project root is not UTF-8".to_string())?
                .to_owned();
            let kind = match root.configured_kind {
                ProjectRootKind::GitCheckout => "git_checkout",
                ProjectRootKind::Directory => "directory",
            };
            #[cfg(unix)]
            let directory_identity = if root.configured_kind == ProjectRootKind::Directory {
                Some(directory_identity(&root.resolved_path)?)
            } else {
                None
            };
            #[cfg(not(unix))]
            let directory_identity = None;
            let identity = if root.configured_kind == ProjectRootKind::GitCheckout {
                Some(checkout_identity(&root.resolved_path)?)
            } else {
                None
            };
            Ok((
                kind.to_string(),
                root.configured_location,
                resolved,
                identity,
                directory_identity,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let validated = validate_blueprint(project).map_err(|error| format!("{error:?}"))?;
    for ((_, location, resolved, identity, directory), root) in roots.iter().zip(validated) {
        if location != &root.configured_location || Path::new(resolved) != root.resolved_path {
            return Err("Project root changed during capture".into());
        }
        if let Some(expected) = directory {
            if directory_identity(&root.resolved_path)? != *expected {
                return Err("Project directory identity changed".into());
            }
        }
        if let Some(expected) = identity {
            verify_checkout_identity(&root.resolved_path, expected)?;
        }
    }
    Ok(ValidatedProjectCapture { roots })
}

/// Validate ordered saved roots without changing or reserving their targets.
///
/// # Errors
/// Returns the configured and resolved paths and a reason for any invalid root or relationship.
pub fn validate_blueprint(
    project: &ProjectBlueprint,
) -> Result<Vec<ValidatedRoot>, BlueprintValidationError> {
    if project.roots.is_empty() {
        return Err(BlueprintValidationError::Empty);
    }
    let mut roots: Vec<ValidatedRoot> = Vec::new();
    for configured in &project.roots {
        let path = Path::new(&configured.location);
        let resolved = std::fs::canonicalize(path).ok();
        let diagnostic = || RootDiagnostic {
            configured_location: configured.location.clone(),
            resolved_path: resolved.clone(),
        };
        let observation = inspect(path).map_err(|reason| BlueprintValidationError::Root {
            root: diagnostic(),
            reason,
        })?;
        let reason = match (configured.kind, observation) {
            (ProjectRootKind::GitCheckout, RootObservation::GitCheckout { .. })
            | (ProjectRootKind::Directory, RootObservation::NonGitDirectory) => None,
            (_, RootObservation::DirectoryInsideCheckout { checkout_root }) => Some(format!(
                "root is inside checkout {}, not a checkout root",
                checkout_root.display()
            )),
            (ProjectRootKind::GitCheckout, RootObservation::NonGitDirectory) => {
                Some("configured Git checkout is a non-Git directory".into())
            }
            (ProjectRootKind::Directory, RootObservation::GitCheckout { .. }) => {
                Some("configured non-Git directory is a Git checkout".into())
            }
            (_, RootObservation::Error(reason)) => Some(reason),
        };
        if let Some(reason) = reason {
            return Err(BlueprintValidationError::Root {
                root: diagnostic(),
                reason,
            });
        }
        let resolved_path = resolved
            .clone()
            .ok_or_else(|| BlueprintValidationError::Root {
                root: diagnostic(),
                reason: "could not resolve root".into(),
            })?;
        let current = ValidatedRoot {
            configured_kind: configured.kind,
            configured_location: configured.location.clone(),
            resolved_path,
        };
        for previous in &roots {
            let first = || RootDiagnostic {
                configured_location: previous.configured_location.clone(),
                resolved_path: Some(previous.resolved_path.clone()),
            };
            let second = || RootDiagnostic {
                configured_location: current.configured_location.clone(),
                resolved_path: Some(current.resolved_path.clone()),
            };
            let relation = physical_relationship(&previous.resolved_path, &current.resolved_path)
                .map_err(|reason| BlueprintValidationError::Relationship {
                first: first(),
                second: second(),
                reason,
            })?;
            if let Some(reason) = relation {
                return Err(BlueprintValidationError::Relationship {
                    first: first(),
                    second: second(),
                    reason: format!(
                        "{reason}; each Project root must be a distinct, non-overlapping directory"
                    ),
                });
            }
        }
        roots.push(current);
    }
    Ok(roots)
}

#[cfg(unix)]
pub(crate) fn physical_relationship(
    first: &Path,
    second: &Path,
) -> Result<Option<&'static str>, String> {
    #[cfg(target_os = "linux")]
    check_mount_relationship(first, second)?;
    physical_identity_relationship(first, second)
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn physical_relationship_with_mountinfo(
    first: &Path,
    second: &Path,
    mountinfo: &[u8],
) -> Result<Option<&'static str>, String> {
    check_mountinfo(mountinfo, first, second)?;
    physical_identity_relationship(first, second)
}

#[cfg(unix)]
fn physical_identity_relationship(
    first: &Path,
    second: &Path,
) -> Result<Option<&'static str>, String> {
    use std::os::unix::fs::MetadataExt;
    fn identity(path: &Path) -> Result<(u64, u64), String> {
        let metadata = std::fs::metadata(path).map_err(|e| {
            format!(
                "cannot inspect physical identity of {}: {e}",
                path.display()
            )
        })?;
        if !metadata.is_dir() {
            return Err(format!("{} is not a directory", path.display()));
        }
        Ok((metadata.dev(), metadata.ino()))
    }
    let a = identity(first)?;
    let b = identity(second)?;
    if a == b {
        return Ok(Some("physical alias"));
    }
    for ancestor in first.ancestors().skip(1) {
        if identity(ancestor)? == b {
            return Ok(Some("ancestor/descendant overlap"));
        }
    }
    for ancestor in second.ancestors().skip(1) {
        if identity(ancestor)? == a {
            return Ok(Some("ancestor/descendant overlap"));
        }
    }
    Ok(None)
}

/// Check that a captured root's ancestry can be established in the Linux mount namespace.
///
/// # Errors
/// Refuses an unobservable mount table or ambiguous mount relationships.
#[cfg(target_os = "linux")]
pub fn verify_inspection_mount(root: &Path) -> Result<(), String> {
    check_mount_relationship(root, root)
}

#[cfg(target_os = "linux")]
fn check_mount_relationship(first: &Path, second: &Path) -> Result<(), String> {
    let mountinfo = std::fs::read("/proc/self/mountinfo")
        .map_err(|e| format!("cannot inspect mount relationships: {e}"))?;
    check_mountinfo(&mountinfo, first, second)
}

#[cfg(target_os = "linux")]
fn check_mountinfo(bytes: &[u8], first: &Path, second: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStringExt;
    fn unescape(bytes: &[u8]) -> Result<PathBuf, String> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                if i + 3 >= bytes.len()
                    || !(b'0'..=b'7').contains(&bytes[i + 1])
                    || !(b'0'..=b'7').contains(&bytes[i + 2])
                    || !(b'0'..=b'7').contains(&bytes[i + 3])
                {
                    return Err("invalid mountinfo escape".into());
                }
                let n = u16::from(bytes[i + 1] - b'0') * 64
                    + u16::from(bytes[i + 2] - b'0') * 8
                    + u16::from(bytes[i + 3] - b'0');
                out.push(u8::try_from(n).map_err(|_| "invalid mountinfo escape")?);
                i += 4;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        Ok(PathBuf::from(std::ffi::OsString::from_vec(out)))
    }
    let mut mounts = Vec::new();
    for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let fields: Vec<_> = line.split(|b| *b == b' ').collect();
        if fields.len() < 7 || !fields.contains(&b"-".as_slice()) {
            return Err("invalid mountinfo record".into());
        }
        mounts.push((
            fields[2].to_vec(),
            unescape(fields[3])?,
            unescape(fields[4])?,
        ));
    }
    if mounts.is_empty() {
        return Err("empty mountinfo".into());
    }
    for path in [first, second] {
        let relevant = mounts
            .iter()
            .filter(|(_, _, point)| path.starts_with(point))
            .max_by_key(|(_, _, point)| point.components().count())
            .ok_or("root has no mount record")?;
        if relevant.1 != Path::new("/")
            || mounts
                .iter()
                .any(|(_, _, point)| point != path && point.starts_with(path))
            || mounts
                .iter()
                .any(|(device, _, point)| device == &relevant.0 && point != &relevant.2)
        {
            return Err(format!(
                "cannot establish physical ancestry across mount aliases for {}",
                path.display()
            ));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn physical_relationship(_first: &Path, _second: &Path) -> Result<Option<&'static str>, String> {
    Err("physical directory identity is unavailable on this platform".into())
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
        .env("GIT_DISCOVERY_ACROSS_FILESYSTEM", "1")
        .env("LC_ALL", "C");
    let output = command
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(&resolved)
        .output()
        .map_err(|e| format!("run git: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.code() == Some(128)
            && output.stdout.is_empty()
            && stderr.trim_end()
                == "fatal: not a git repository (or any of the parent directories): .git"
            && !has_git_marker(&resolved)?
        {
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

pub(crate) fn has_git_marker(path: &Path) -> Result<bool, String> {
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
    use crate::{Database, ProjectBlueprintRoot};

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

    fn blueprint(roots: Vec<ProjectBlueprintRoot>) -> ProjectBlueprint {
        ProjectBlueprint {
            id: "id".into(),
            name: "name".into(),
            roots,
        }
    }

    fn root(kind: ProjectRootKind, path: &Path) -> ProjectBlueprintRoot {
        ProjectBlueprintRoot {
            kind,
            location: path.to_str().unwrap().into(),
        }
    }

    #[tokio::test]
    async fn saved_reopened_blueprint_validates_in_order_and_rejects_bad_roots() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        let folder = temp.path().join("folder");
        std::fs::create_dir(&checkout).unwrap();
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("kept"), "unchanged").unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        let dbpath = temp.path().join("db");
        let db = Database::open_migrated_for_test(dbpath.to_str().unwrap())
            .await
            .unwrap();
        let roots = vec![
            root(ProjectRootKind::GitCheckout, &checkout),
            root(ProjectRootKind::Directory, &folder),
        ];
        db.insert_project_blueprint("validation", "name", &roots)
            .await
            .unwrap();
        drop(db);
        let db = Database::open_migrated_for_test(dbpath.to_str().unwrap())
            .await
            .unwrap();
        let loaded = db
            .get_project_blueprint("validation")
            .await
            .unwrap()
            .unwrap();
        let validated = validate_blueprint(&loaded).unwrap();
        assert_eq!(
            validated
                .iter()
                .map(|r| &r.configured_location)
                .collect::<Vec<_>>(),
            roots.iter().map(|r| &r.location).collect::<Vec<_>>()
        );
        assert_eq!(validated[0].resolved_path, checkout.canonicalize().unwrap());
        assert_eq!(validated[1].resolved_path, folder.canonicalize().unwrap());
        assert_eq!(
            std::fs::read_to_string(folder.join("kept")).unwrap(),
            "unchanged"
        );
        for bad in [
            root(ProjectRootKind::Directory, &checkout),
            root(ProjectRootKind::GitCheckout, &folder),
            root(ProjectRootKind::Directory, &temp.path().join("missing")),
        ] {
            assert!(matches!(
                validate_blueprint(&blueprint(vec![bad])),
                Err(BlueprintValidationError::Root { .. })
            ));
        }
        let nested = checkout.join("nested");
        std::fs::create_dir(&nested).unwrap();
        assert!(matches!(
            validate_blueprint(&blueprint(vec![root(
                ProjectRootKind::GitCheckout,
                &nested
            )])),
            Err(BlueprintValidationError::Root { .. })
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reopened_unreadable_root_is_rejected_when_access_is_denied() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("unreadable");
        std::fs::create_dir(&directory).unwrap();
        let dbpath = temp.path().join("db");
        let db = Database::open_migrated_for_test(dbpath.to_str().unwrap())
            .await
            .unwrap();
        db.insert_project_blueprint(
            "unreadable",
            "name",
            &[root(ProjectRootKind::Directory, &directory)],
        )
        .await
        .unwrap();
        drop(db);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o000)).unwrap();
        let inaccessible = std::fs::read_dir(&directory).is_err();
        let db = Database::open_migrated_for_test(dbpath.to_str().unwrap())
            .await
            .unwrap();
        let saved = db
            .get_project_blueprint("unreadable")
            .await
            .unwrap()
            .unwrap();
        let result = validate_blueprint(&saved);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        if inaccessible {
            assert!(matches!(result, Err(BlueprintValidationError::Root { .. })));
        }
    }

    #[cfg(unix)]
    #[test]
    fn relationships_report_both_paths_and_physical_reason() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("parent");
        let child = parent.join("child");
        let alias = temp.path().join("alias");
        std::fs::create_dir_all(&child).unwrap();
        std::os::unix::fs::symlink(&parent, &alias).unwrap();
        for (second, reason) in [
            (&alias, "physical alias"),
            (&child, "ancestor/descendant overlap"),
        ] {
            let result = validate_blueprint(&blueprint(vec![
                root(ProjectRootKind::Directory, &parent),
                root(ProjectRootKind::Directory, second),
            ]));
            let Err(BlueprintValidationError::Relationship {
                first,
                second: other,
                reason: actual,
            }) = result
            else {
                panic!("expected relationship error");
            };
            assert_eq!(first.configured_location, parent.to_str().unwrap());
            assert_eq!(other.configured_location, second.to_str().unwrap());
            assert_eq!(first.resolved_path.unwrap(), parent.canonicalize().unwrap());
            assert_eq!(other.resolved_path.unwrap(), second.canonicalize().unwrap());
            assert!(actual.contains(reason));
        }
    }

    #[cfg(unix)]
    #[test]
    fn distinct_worktrees_of_one_repository_are_not_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        let worktree = temp.path().join("worktree");
        std::fs::create_dir(&checkout).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        assert!(phoenix_core::git::test_command(&[
            ("user.name", "Test"),
            ("user.email", "test@example.invalid")
        ])
        .args(["commit", "--allow-empty", "-qm", "initial"])
        .current_dir(&checkout)
        .status()
        .unwrap()
        .success());
        assert!(phoenix_core::git::test_command(&[])
            .args(["worktree", "add", "-q", "-b", "other"])
            .arg(&worktree)
            .current_dir(&checkout)
            .status()
            .unwrap()
            .success());
        let result = validate_blueprint(&blueprint(vec![
            root(ProjectRootKind::GitCheckout, &checkout),
            root(ProjectRootKind::GitCheckout, &worktree),
        ]))
        .unwrap();
        assert_eq!(result.len(), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mount_aliases_and_nested_mounts_fail_closed() {
        let clean =
            b"1 0 8:1 / / rw - ext4 /dev/root rw\n2 1 8:2 / /other rw - ext4 /dev/other rw\n";
        assert!(check_mountinfo(clean, Path::new("/parent"), Path::new("/other/folder")).is_ok());
        let bind = b"1 0 8:1 / / rw - ext4 /dev/root rw\n2 1 8:1 /parent/child /alias rw - ext4 /dev/root rw\n";
        assert!(check_mountinfo(bind, Path::new("/parent"), Path::new("/alias")).is_err());
        let nested = b"1 0 8:1 / / rw - ext4 /dev/root rw\n2 1 8:2 / /parent/mount rw - ext4 /dev/other rw\n";
        assert!(check_mountinfo(nested, Path::new("/parent"), Path::new("/elsewhere")).is_err());
        assert!(check_mountinfo(b"malformed", Path::new("/a"), Path::new("/b")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn non_git_directory_across_filesystem_boundary() {
        use std::os::unix::fs::MetadataExt;
        let Ok(temp) = tempfile::Builder::new()
            .prefix("phoenix-observe-")
            .tempdir_in("/dev/shm")
        else {
            return;
        };
        if std::fs::metadata(temp.path()).unwrap().dev() == std::fs::metadata("/").unwrap().dev() {
            return;
        }
        assert_eq!(
            inspect(temp.path()).unwrap(),
            RootObservation::NonGitDirectory
        );
    }

    #[cfg(unix)]
    #[test]
    fn arbitrary_git_failure_text_is_not_a_non_git_result() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("fake-git");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'fatal: corruption: not a git repository' >&2\nexit 128\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(inspect_with_command(temp.path(), Command::new(script)).is_err());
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
