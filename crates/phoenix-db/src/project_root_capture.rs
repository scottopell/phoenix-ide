use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

#[derive(Debug)]
pub struct RootCapture {
    roots: Vec<CapturedRoot>,
}

#[derive(Debug)]
pub struct CapturedRoot {
    configured_path: PathBuf,
    resolved_path: PathBuf,
    identity: DirectoryIdentity,
    ordinal: usize,
    classification: RootClassification,
}

/// Filesystem-reported device, inode and birth time; this is not a cryptographic
/// identity and depends on the filesystem preserving and reporting those values.
/// Unsupported platforms and filesystems without birth time fail closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryIdentity {
    pub device: String,
    pub file: String,
    pub birth: String,
}

impl DirectoryIdentity {
    /// Observes the filesystem identity metadata for a directory.
    ///
    /// # Errors
    /// Returns an I/O error when the path is not a directory or its identity cannot be read.
    pub fn observe(path: &Path) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = std::fs::metadata(path)?;
            if !metadata.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "root is not a directory",
                ));
            }
            let birth = metadata
                .created()?
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            Ok(Self {
                device: metadata.dev().to_string(),
                file: metadata.ino().to_string(),
                birth: format!("{}:{:09}", birth.as_secs(), birth.subsec_nanos()),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "directory identity unavailable",
            ))
        }
    }
}

#[derive(Debug)]
pub enum RootClassification {
    GitCheckout(GitCheckout),
    NonGitDirectory,
}

#[derive(Debug)]
pub struct GitCheckout {
    checkout_root: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum RootCaptureError {
    #[error("at least one root is required")]
    Empty,
    #[error("root {configured:?} could not be resolved: {source}")]
    Resolve {
        configured: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("root {configured:?} is not a directory (resolved to {resolved:?})")]
    NotDirectory {
        configured: PathBuf,
        resolved: PathBuf,
    },
    #[error(
        "roots {first_configured:?} and {second_configured:?} resolve to the same path {resolved:?}"
    )]
    Alias {
        first_configured: PathBuf,
        second_configured: PathBuf,
        resolved: PathBuf,
    },
    #[error(
        "roots {first_configured:?} -> {first_resolved:?} and {second_configured:?} -> {second_resolved:?} overlap"
    )]
    Overlap {
        first_configured: PathBuf,
        first_resolved: PathBuf,
        second_configured: PathBuf,
        second_resolved: PathBuf,
    },
    #[error("Git checkout status for root {resolved:?} could not be determined: {reason}")]
    GitDetection { resolved: PathBuf, reason: String },
    #[error("Git checkout root for {resolved:?} could not be resolved: {source}")]
    CheckoutRootResolve {
        resolved: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("root {resolved:?} could not be enumerated: {source}")]
    Enumerate {
        resolved: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "physical relationship between roots {first_resolved:?} and {second_resolved:?} could not be established: {source}"
    )]
    PhysicalRelationship {
        first_resolved: PathBuf,
        second_resolved: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn classify_root(path: &Path) -> Result<RootClassification, RootCaptureError> {
    let mut command = phoenix_core::git::command();
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
        "GIT_NAMESPACE",
        "GIT_SHALLOW_FILE",
        "GIT_PREFIX",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_QUARANTINE_PATH",
        "GIT_CONFIG",
    ] {
        command.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        if name
            .to_str()
            .is_some_and(|name| name.starts_with("GIT_CONFIG_"))
        {
            command.env_remove(name);
        }
    }
    let null_config = if cfg!(windows) { "NUL" } else { "/dev/null" };
    command.env("GIT_CONFIG_GLOBAL", null_config);
    command.env("GIT_CONFIG_SYSTEM", null_config);
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    let output = command
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(path)
        .output()
        .map_err(|error| RootCaptureError::GitDetection {
            resolved: path.to_path_buf(),
            reason: error.to_string(),
        })?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let repository_root = parse_checkout_root(output.status.success(), &output.stdout, &stderr)
        .map_err(|reason| RootCaptureError::GitDetection {
            resolved: path.to_path_buf(),
            reason,
        })?;
    match repository_root {
        Some(root) => {
            let checkout_root = std::fs::canonicalize(root).map_err(|source| {
                RootCaptureError::CheckoutRootResolve {
                    resolved: path.to_path_buf(),
                    source,
                }
            })?;
            if same_directory_identity(path, &checkout_root).map_err(|source| {
                RootCaptureError::PhysicalRelationship {
                    first_resolved: path.to_path_buf(),
                    second_resolved: checkout_root.clone(),
                    source,
                }
            })? {
                Ok(RootClassification::GitCheckout(GitCheckout {
                    checkout_root,
                }))
            } else {
                Ok(RootClassification::NonGitDirectory)
            }
        }
        None => Ok(RootClassification::NonGitDirectory),
    }
}

fn parse_checkout_root(
    success: bool,
    stdout: &[u8],
    stderr: &str,
) -> Result<Option<PathBuf>, String> {
    if success {
        let root = stdout.strip_suffix(b"\n").unwrap_or(stdout);
        if root.is_empty() {
            return Err("git returned an empty checkout root".to_owned());
        }
        #[cfg(unix)]
        let root = PathBuf::from(OsString::from_vec(root.to_vec()));
        #[cfg(not(unix))]
        let root = PathBuf::from(
            std::str::from_utf8(root)
                .map_err(|_| "Git checkout root is not valid platform text")?,
        );
        return Ok(Some(root));
    }
    if stderr.contains("not a git repository") {
        return Ok(None);
    }
    Err(format!("git rev-parse failed: {}", stderr.trim()))
}

fn same_directory_identity(left: &Path, right: &Path) -> std::io::Result<bool> {
    let left_metadata = std::fs::metadata(left)?;
    let right_metadata = std::fs::metadata(right)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(left_metadata.dev() == right_metadata.dev()
            && left_metadata.ino() == right_metadata.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (left_metadata, right_metadata);
        Ok(std::fs::canonicalize(left)? == std::fs::canonicalize(right)?)
    }
}

fn physically_overlaps(left: &Path, right: &Path) -> std::io::Result<bool> {
    for (candidate, other) in [(left, right), (right, left)] {
        let mut ancestor = candidate.to_path_buf();
        loop {
            if same_directory_identity(&ancestor, other)? {
                return Ok(true);
            }
            let Some(parent) = ancestor.parent() else {
                break;
            };
            if parent == ancestor {
                break;
            }
            ancestor = parent.to_path_buf();
        }
    }
    Ok(false)
}

impl RootCapture {
    /// Resolve and validate the complete ordered root set without mutating it.
    ///
    /// # Errors
    /// Returns [`RootCaptureError`] when a root is invalid, overlaps another root, or cannot be inspected.
    pub fn new(configured_paths: &[PathBuf]) -> Result<Self, RootCaptureError> {
        if configured_paths.is_empty() {
            return Err(RootCaptureError::Empty);
        }

        let mut resolved: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(configured_paths.len());
        for configured in configured_paths {
            let resolved_path =
                std::fs::canonicalize(configured).map_err(|source| RootCaptureError::Resolve {
                    configured: configured.clone(),
                    source,
                })?;
            if !resolved_path.is_dir() {
                return Err(RootCaptureError::NotDirectory {
                    configured: configured.clone(),
                    resolved: resolved_path,
                });
            }
            let entries = std::fs::read_dir(&resolved_path).map_err(|source| {
                RootCaptureError::Enumerate {
                    resolved: resolved_path.clone(),
                    source,
                }
            })?;
            for entry in entries {
                entry.map_err(|source| RootCaptureError::Enumerate {
                    resolved: resolved_path.clone(),
                    source,
                })?;
            }
            for (prior_configured, prior_resolved) in &resolved {
                let identical =
                    same_directory_identity(prior_resolved, &resolved_path).map_err(|source| {
                        RootCaptureError::PhysicalRelationship {
                            first_resolved: prior_resolved.clone(),
                            second_resolved: resolved_path.clone(),
                            source,
                        }
                    })?;
                if identical {
                    return Err(RootCaptureError::Alias {
                        first_configured: prior_configured.clone(),
                        second_configured: configured.clone(),
                        resolved: resolved_path,
                    });
                }
                if physically_overlaps(prior_resolved, &resolved_path).map_err(|source| {
                    RootCaptureError::PhysicalRelationship {
                        first_resolved: prior_resolved.clone(),
                        second_resolved: resolved_path.clone(),
                        source,
                    }
                })? {
                    return Err(RootCaptureError::Overlap {
                        first_configured: prior_configured.clone(),
                        first_resolved: prior_resolved.clone(),
                        second_configured: configured.clone(),
                        second_resolved: resolved_path,
                    });
                }
            }
            resolved.push((configured.clone(), resolved_path));
        }

        let roots = resolved
            .into_iter()
            .enumerate()
            .map(|(ordinal, (configured_path, resolved_path))| {
                let identity = DirectoryIdentity::observe(&resolved_path).map_err(|source| {
                    RootCaptureError::Resolve {
                        configured: configured_path.clone(),
                        source,
                    }
                })?;
                let classification = classify_root(&resolved_path)?;
                Ok(CapturedRoot {
                    configured_path,
                    resolved_path,
                    identity,
                    ordinal,
                    classification,
                })
            })
            .collect::<Result<_, RootCaptureError>>()?;
        Ok(Self { roots })
    }

    #[must_use]
    pub fn roots(&self) -> &[CapturedRoot] {
        &self.roots
    }
}

impl CapturedRoot {
    #[must_use]
    pub fn ordinal(&self) -> usize {
        self.ordinal
    }

    #[must_use]
    pub fn configured_path(&self) -> &Path {
        &self.configured_path
    }

    #[must_use]
    pub fn resolved_path(&self) -> &Path {
        &self.resolved_path
    }

    #[must_use]
    pub fn identity(&self) -> &DirectoryIdentity {
        &self.identity
    }

    #[must_use]
    pub fn classification(&self) -> &RootClassification {
        &self.classification
    }
}

impl GitCheckout {
    #[must_use]
    pub fn checkout_root(&self) -> &Path {
        &self.checkout_root
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    fn git(cwd: &Path, args: &[&str]) {
        let output = phoenix_core::git::test_command(&[])
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_repo(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        git(path, &["init", "-b", "main"]);
        git(path, &["config", "user.email", "test@example.invalid"]);
        git(path, &["config", "user.name", "Root Capture Test"]);
        std::fs::write(path.join("seed"), "seed").unwrap();
        git(path, &["add", "seed"]);
        git(path, &["commit", "-m", "initial"]);
    }

    #[test]
    fn git_checkout_classification_does_not_imply_workspace_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        git_repo(&repo);

        let root = RootCapture::new(&[repo]).unwrap();
        assert!(matches!(
            root.roots()[0].classification(),
            RootClassification::GitCheckout(_)
        ));
    }

    #[test]
    fn only_explicit_not_a_repository_is_classified_as_non_git() {
        assert!(matches!(
            parse_checkout_root(
                false,
                b"",
                "fatal: not a git repository (or any of the parent directories): .git\n"
            ),
            Ok(None)
        ));
        assert!(
            parse_checkout_root(
                false,
                b"",
                "fatal: bad config file line 2 in .git/config\\n"
            )
            .is_err()
        );
        assert!(parse_checkout_root(true, b"", "").is_err());
    }

    #[test]
    fn git_detection_errors_reject_capture_instead_of_becoming_non_git() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        git_repo(&repo);
        std::fs::write(repo.join(".git/config"), "[broken\n").unwrap();

        let error = RootCapture::new(std::slice::from_ref(&repo)).unwrap_err();
        assert!(matches!(error, RootCaptureError::GitDetection { .. }));
        assert!(error.to_string().contains("could not be determined"));
    }

    #[test]
    fn keeps_input_order_and_classifies_exact_checkout_versus_subdirectory() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        git_repo(&repo);
        let nested = repo.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let shared = tmp.path().join("shared");
        std::fs::create_dir(&shared).unwrap();

        let capture = RootCapture::new(&[repo.clone(), shared.clone()]).unwrap();
        let roots = capture.roots();
        assert_eq!(
            roots.iter().map(CapturedRoot::ordinal).collect::<Vec<_>>(),
            [0, 1]
        );
        let RootClassification::GitCheckout(checkout) = roots[0].classification() else {
            panic!("Git checkout was not classified as Git");
        };
        assert_eq!(
            checkout.checkout_root(),
            std::fs::canonicalize(&repo).unwrap()
        );
        assert!(matches!(
            roots[1].classification(),
            RootClassification::NonGitDirectory
        ));
        let nested_capture = RootCapture::new(std::slice::from_ref(&nested)).unwrap();
        assert!(matches!(
            nested_capture.roots()[0].classification(),
            RootClassification::NonGitDirectory
        ));
        assert_eq!(nested_capture.roots()[0].configured_path(), nested);
        assert_eq!(
            nested_capture.roots()[0].resolved_path(),
            std::fs::canonicalize(nested).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn checkout_output_preserves_non_utf8_path_bytes_and_strips_only_final_newline() {
        let raw = b"/tmp/path-\xff\n";
        let path = parse_checkout_root(true, raw, "").unwrap().unwrap();
        assert_eq!(path.as_os_str().as_bytes(), b"/tmp/path-\xff");
        let with_spaces = parse_checkout_root(true, b"/tmp/path \n", "")
            .unwrap()
            .unwrap();
        assert_eq!(with_spaces, PathBuf::from("/tmp/path "));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_alias_with_both_input_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("dir");
        std::fs::create_dir(&dir).unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&dir, &alias).unwrap();

        let error = RootCapture::new(&[dir.clone(), alias.clone()]).unwrap_err();
        assert!(matches!(error, RootCaptureError::Alias { .. }));
        assert!(error.to_string().contains("dir"));
        assert!(error.to_string().contains("alias"));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_root_enumeration_is_a_capture_error() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("unreadable");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o0)).unwrap();
        let enumeration_denied = std::fs::read_dir(&root).is_err();
        if enumeration_denied {
            assert!(matches!(
                RootCapture::new(std::slice::from_ref(&root)),
                Err(RootCaptureError::Enumerate { .. })
            ));
        }
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn rejects_ancestor_overlap_and_invalid_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("parent");
        let child = parent.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let file = tmp.path().join("file");
        std::fs::write(&file, "not a directory").unwrap();
        let missing = tmp.path().join("missing");

        assert!(matches!(
            RootCapture::new(&[]),
            Err(RootCaptureError::Empty)
        ));
        assert!(matches!(
            RootCapture::new(&[parent.clone(), child.clone()]),
            Err(RootCaptureError::Overlap { .. })
        ));
        assert!(matches!(
            RootCapture::new(&[file]),
            Err(RootCaptureError::NotDirectory { .. })
        ));
        assert!(matches!(
            RootCapture::new(&[missing]),
            Err(RootCaptureError::Resolve { .. })
        ));
    }

    #[test]
    fn permits_distinct_worktrees_of_the_same_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        git_repo(&repo);
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        git(
            &repo,
            &["worktree", "add", "-b", "first", first.to_str().unwrap()],
        );
        git(
            &repo,
            &["worktree", "add", "-b", "second", second.to_str().unwrap()],
        );

        let capture = RootCapture::new(&[first.clone(), second.clone()]).unwrap();
        assert_eq!(capture.roots().len(), 2);
        for (ordinal, root) in capture.roots().iter().enumerate() {
            let RootClassification::GitCheckout(checkout) = root.classification() else {
                panic!("worktree was not classified as Git");
            };
            assert_eq!(root.ordinal(), ordinal);
            assert_eq!(
                checkout.checkout_root(),
                std::fs::canonicalize(if ordinal == 0 { &first } else { &second }).unwrap()
            );
        }
        assert_ne!(
            capture.roots()[0].resolved_path(),
            capture.roots()[1].resolved_path()
        );
    }
}
