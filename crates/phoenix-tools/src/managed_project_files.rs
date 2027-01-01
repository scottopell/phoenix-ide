pub mod edit;

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod inspect;

pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug)]
pub enum CreateError {
    Refused(io::Error),
    Partial(io::Error),
}

fn pinned_root(root: &Path, identity: &str) -> io::Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)?;
    let metadata = dir.metadata()?;
    if format!("{}:{}", metadata.dev(), metadata.ino()) != identity {
        return Err(io::Error::other("managed checkout identity changed"));
    }
    Ok(dir)
}

fn leaf(name: &str) -> io::Result<CString> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.eq_ignore_ascii_case(".git")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only a root-level non-Git file is supported",
        ));
    }
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in file name"))
}

/// Validates a root-level managed file name before durable admission.
///
/// # Errors
/// Rejects empty, traversal, Git metadata and NUL-containing names.
pub fn validate_leaf(name: &str) -> io::Result<()> {
    leaf(name).map(|_| ())
}

fn open_at(dir: &File, name: &CString, flags: i32, mode: u32) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            mode,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

/// Reads a regular root-level file from an identity-pinned managed checkout.
///
/// # Errors
/// Rejects unsafe names, substituted roots, non-regular files, links and oversized files.
pub fn read(root: &Path, identity: &str, name: &str) -> io::Result<Vec<u8>> {
    let name = leaf(name)?;
    let dir = pinned_root(root, identity)?;
    let file = open_at(&dir, &name, libc::O_RDONLY | libc::O_NONBLOCK, 0)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(io::Error::other("unsupported managed file"));
    }
    let mut bytes = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(io::Error::other("managed file too large"));
    }
    Ok(bytes)
}

/// Creates a root-level file without replacing any existing directory entry.
/// A `Partial` error means creation succeeded but writing or synchronization failed;
/// the caller must inspect the path before deciding whether to retry.
///
/// # Errors
/// Refuses unsafe names, oversized input, substituted roots and existing entries.
pub fn create(root: &Path, identity: &str, name: &str, bytes: &[u8]) -> Result<(), CreateError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(CreateError::Refused(io::Error::new(
            io::ErrorKind::InvalidInput,
            "managed file too large",
        )));
    }
    let name = leaf(name).map_err(CreateError::Refused)?;
    let dir = pinned_root(root, identity).map_err(CreateError::Refused)?;
    let mut file = open_at(
        &dir,
        &name,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        0o600,
    )
    .map_err(CreateError::Refused)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| dir.sync_all())
        .map_err(CreateError::Partial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn validates_managed_leaf_before_admission() {
        for name in ["", ".", "..", "../file", ".git", ".GIT", "a\0b"] {
            assert!(validate_leaf(name).is_err(), "accepted {name:?}");
        }
        assert!(validate_leaf("new-file").is_ok());
    }

    #[test]
    fn substituted_checkout_is_not_used() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("root");
        let moved = parent.path().join("moved");
        std::fs::create_dir(&root).unwrap();
        let metadata = std::fs::metadata(&root).unwrap();
        let identity = format!("{}:{}", metadata.dev(), metadata.ino());
        std::fs::rename(&root, &moved).unwrap();
        std::fs::create_dir(&root).unwrap();
        assert!(matches!(
            create(&root, &identity, "target", b"data"),
            Err(CreateError::Refused(_))
        ));
        assert!(!root.join("target").exists());
        assert!(!moved.join("target").exists());
    }

    #[test]
    fn competing_creations_have_one_winner() {
        let root = tempfile::tempdir().unwrap();
        let metadata = std::fs::metadata(root.path()).unwrap();
        let identity = format!("{}:{}", metadata.dev(), metadata.ino());
        let barrier = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                barrier.wait();
                create(root.path(), &identity, "target", b"first")
            });
            let second = scope.spawn(|| {
                barrier.wait();
                create(root.path(), &identity, "target", b"second")
            });
            barrier.wait();
            let outcomes = [first.join().unwrap(), second.join().unwrap()];
            assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
            assert_eq!(
                outcomes
                    .iter()
                    .filter(|outcome| matches!(outcome, Err(CreateError::Refused(_))))
                    .count(),
                1
            );
        });
        let bytes = std::fs::read(root.path().join("target")).unwrap();
        assert!(bytes == b"first" || bytes == b"second");
    }

    #[test]
    fn hard_link_to_external_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("managed");
        std::fs::create_dir(&root).unwrap();
        let external = tmp.path().join("external");
        std::fs::write(&external, b"private").unwrap();
        std::fs::hard_link(&external, root.join("linked")).unwrap();
        let metadata = std::fs::metadata(&root).unwrap();
        let identity = format!("{}:{}", metadata.dev(), metadata.ino());
        assert!(read(&root, &identity, "linked").is_err());
        assert!(matches!(
            create(&root, &identity, "linked", b"new"),
            Err(CreateError::Refused(_))
        ));
        assert_eq!(std::fs::read(external).unwrap(), b"private");
    }

    #[test]
    fn managed_root_read_and_no_clobber_creation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("managed");
        let sibling = tmp.path().join("sibling");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(sibling.join("sentinel"), b"original").unwrap();
        let m = std::fs::metadata(&root).unwrap();
        let identity = format!("{}:{}", m.dev(), m.ino());
        create(&root, &identity, "new", b"contents").unwrap();
        assert_eq!(read(&root, &identity, "new").unwrap(), b"contents");
        assert!(matches!(
            create(&root, &identity, "new", b"overwrite"),
            Err(CreateError::Refused(_))
        ));
        symlink(sibling.join("sentinel"), root.join("link")).unwrap();
        assert!(read(&root, &identity, "link").is_err());
        assert!(matches!(
            create(&root, &identity, "link", b"overwrite"),
            Err(CreateError::Refused(_))
        ));
        for bad in [".git", ".GIT", "../sentinel", "a/b", "", ".", ".."] {
            assert!(matches!(
                create(&root, &identity, bad, b"x"),
                Err(CreateError::Refused(_))
            ));
        }
        assert!(matches!(
            create(&root, "wrong", "other", b"x"),
            Err(CreateError::Refused(_))
        ));
        assert_eq!(
            std::fs::read(sibling.join("sentinel")).unwrap(),
            b"original"
        );
        assert_eq!(std::fs::read(root.join("new")).unwrap(), b"contents");
    }
}
