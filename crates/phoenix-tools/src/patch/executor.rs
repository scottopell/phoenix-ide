//! Effect execution for real filesystem operations

use super::types::PatchEffect;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// Drop guard that removes a staging temp file if an atomic write fails before rename.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Resolve symlink targets so atomic rename updates the target file instead of
/// replacing the symlink itself (preserving `fs::write` symlink semantics).
fn resolve_write_target(path: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if let Ok(resolved) = fs::canonicalize(path) {
                Ok(resolved)
            } else {
                let link_target = fs::read_link(path)?;
                if link_target.is_absolute() {
                    Ok(link_target)
                } else {
                    Ok(path
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(link_target))
                }
            }
        }
        Ok(_) => Ok(path.to_path_buf()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    let target = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    fs::File::open(target)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// Write `content` atomically to `path` via a unique sibling temp file, `sync_all`,
/// `rename`, and parent-directory `fsync`. Preserves existing file permissions and
/// cleans up the temp file on any I/O error so a failed or crashed write never
/// truncates or corrupts the target file.
fn write_file_atomic(path: &Path, content: &str) -> io::Result<()> {
    let target = resolve_write_target(path)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    // Track missing ancestors before `create_dir_all` so newly created directories
    // are also synced for crash durability.
    let mut missing_ancestors = Vec::new();
    let mut cursor = parent;
    while !cursor.exists() {
        missing_ancestors.push(cursor.to_path_buf());
        match cursor.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(next) => cursor = next,
            None => break,
        }
    }
    if !missing_ancestors.is_empty() {
        fs::create_dir_all(parent)?;
    }

    let existing_perms = fs::metadata(&target).ok().map(|m| m.permissions());

    let tmp_name = format!(".phoenix-patch-{}.tmp", uuid::Uuid::new_v4());
    let tmp_path = parent.join(tmp_name);
    let mut guard = TempFileGuard::new(tmp_path.clone());

    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        if let Some(perms) = existing_perms {
            file.set_permissions(perms)?;
        }
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
    }

    fs::rename(&tmp_path, &target)?;
    guard.disarm();

    sync_dir(parent)?;
    // Sync the pre-existing ancestor that owns any newly created directory chain.
    if let Some(top_created) = missing_ancestors.last() {
        if let Some(existing_parent) = top_created.parent() {
            sync_dir(existing_parent)?;
        }
    }
    Ok(())
}

/// Execute patch effects against the real filesystem
pub fn execute_effects(effects: &[PatchEffect]) -> Result<(), io::Error> {
    for effect in effects {
        match effect {
            PatchEffect::WriteFile { path, content } => {
                write_file_atomic(path, content)?;
            }
        }
    }
    Ok(())
}

/// Read file content, returning None if file doesn't exist
pub fn read_file_content(path: &Path) -> Result<Option<String>, io::Error> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(Some(content)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_write_creates_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.txt");

        execute_effects(&[PatchEffect::WriteFile {
            path: path.clone(),
            content: "hello world".to_string(),
        }])
        .unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "hello world");
    }

    #[test]
    fn test_write_creates_parent_dirs() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("a/b/c/test.txt");

        execute_effects(&[PatchEffect::WriteFile {
            path: path.clone(),
            content: "nested".to_string(),
        }])
        .unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "nested");
    }

    #[test]
    fn test_read_existing_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.txt");
        fs::write(&path, "content").unwrap();

        let content = read_file_content(&path).unwrap();
        assert_eq!(content, Some("content".to_string()));
    }

    #[test]
    fn test_read_nonexistent_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nonexistent.txt");

        let content = read_file_content(&path).unwrap();
        assert_eq!(content, None);
    }

    #[cfg(unix)]
    #[test]
    fn test_write_preserves_permissions_and_leaves_no_temp_files() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempdir().unwrap();
        let path = dir.path().join("script.sh");
        fs::write(&path, "#!/bin/sh\necho old\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();

        execute_effects(&[PatchEffect::WriteFile {
            path: path.clone(),
            content: "#!/bin/sh\necho new\n".to_string(),
        }])
        .unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "#!/bin/sh\necho new\n");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn test_write_follows_symlink_atomically() {
        let dir = tempdir().unwrap();
        let real = dir.path().join("real.txt");
        let link = dir.path().join("link.txt");
        fs::write(&real, "before").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        execute_effects(&[PatchEffect::WriteFile {
            path: link.clone(),
            content: "after".to_string(),
        }])
        .unwrap();

        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "after");
    }
}
