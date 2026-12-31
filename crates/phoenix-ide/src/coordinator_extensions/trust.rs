//! Trusted-path reads for operator configuration.
//!
//! Every directory on the resolved path from the trust anchor, every symlink
//! met on the way, and every symlink target is checked: owned by a trusted uid
//! and not group- or world-writable. The sticky bit does not excuse a writable
//! directory. Files are opened once and validated on the opened handle.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

const MAX_SYMLINK_HOPS: usize = 16;
const UNSAFE_MODE_BITS: u32 = 0o022;

/// A failed trusted read.
#[derive(Debug, PartialEq, Eq)]
pub enum TrustError {
    /// The final path component does not exist; nothing is configured.
    Missing,
    /// The path is present but not trustworthy, or unreadable.
    Unsafe(String),
}

impl std::fmt::Display for TrustError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("not present"),
            Self::Unsafe(reason) => f.write_str(reason),
        }
    }
}

fn unsafe_path(reason: impl Into<String>) -> TrustError {
    TrustError::Unsafe(reason.into())
}

/// Where trust begins and which owners count as trusted.
#[derive(Debug, Clone)]
pub struct PathTrust {
    anchor: PathBuf,
    trusted_uids: Vec<u32>,
}

impl PathTrust {
    /// Production policy: anchored at `/`, trusting root and the effective user.
    #[must_use]
    pub fn production() -> Self {
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        Self {
            anchor: PathBuf::from("/"),
            trusted_uids: vec![0, euid],
        }
    }

    /// Test seam: trust begins at `anchor` and only `trusted_uids` own trusted paths.
    #[must_use]
    pub fn anchored(anchor: impl Into<PathBuf>, trusted_uids: Vec<u32>) -> Self {
        Self {
            anchor: anchor.into(),
            trusted_uids,
        }
    }

    fn check_dir(&self, path: &Path, meta: &std::fs::Metadata) -> Result<(), TrustError> {
        self.check_owner(path, meta)?;
        if meta.mode() & UNSAFE_MODE_BITS != 0 {
            return Err(unsafe_path(format!(
                "{} is group- or world-writable",
                path.display()
            )));
        }
        Ok(())
    }

    fn check_owner(&self, path: &Path, meta: &std::fs::Metadata) -> Result<(), TrustError> {
        if self.trusted_uids.contains(&meta.uid()) {
            Ok(())
        } else {
            Err(unsafe_path(format!(
                "{} is owned by an untrusted user",
                path.display()
            )))
        }
    }

    /// Resolve `path` to a canonical directory, validating every directory and
    /// symlink on the way (including each symlink's target chain).
    ///
    /// # Errors
    /// [`TrustError::Missing`] when a component does not exist;
    /// [`TrustError::Unsafe`] for any untrusted component.
    pub fn resolve_dir(&self, path: &Path) -> Result<PathBuf, TrustError> {
        self.resolve_dir_inner(path, false)
    }

    /// Resolve the directory of a precedence override. A dangling directory link is not absence.
    pub(crate) fn resolve_override_dir(&self, path: &Path) -> Result<PathBuf, TrustError> {
        self.resolve_dir_inner(path, true)
    }

    fn resolve_dir_inner(
        &self,
        path: &Path,
        fail_on_dangling_link: bool,
    ) -> Result<PathBuf, TrustError> {
        if !path.is_absolute() {
            return Err(unsafe_path(format!("{} is not absolute", path.display())));
        }
        let relative = path
            .strip_prefix(&self.anchor)
            .map_err(|_| unsafe_path(format!("{} is outside the trust anchor", path.display())))?;
        let mut resolved = self.anchor.clone();
        let anchor_meta = std::fs::symlink_metadata(&resolved)
            .map_err(|e| unsafe_path(format!("trust anchor {}: {e}", resolved.display())))?;
        if !anchor_meta.is_dir() {
            return Err(unsafe_path("trust anchor is not a directory"));
        }
        self.check_dir(&resolved, &anchor_meta)?;
        let mut pending: VecDeque<(OsString, bool)> = relative
            .components()
            .map(|c| (c.as_os_str().to_owned(), false))
            .collect();
        let mut hops = 0usize;
        while let Some((part, part_of_link_target)) = pending.pop_front() {
            if part == "." {
                continue;
            }
            if part == ".." {
                if resolved == self.anchor {
                    return Err(unsafe_path("path climbs above the trust anchor"));
                }
                resolved.pop();
                continue;
            }
            let candidate = resolved.join(&part);
            let meta = match std::fs::symlink_metadata(&candidate) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(if fail_on_dangling_link && part_of_link_target {
                        unsafe_path("override directory has a dangling symlink")
                    } else {
                        TrustError::Missing
                    })
                }
                Err(e) => return Err(unsafe_path(format!("{}: {e}", candidate.display()))),
            };
            if meta.file_type().is_symlink() {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return Err(unsafe_path("too many symbolic links"));
                }
                self.check_owner(&candidate, &meta)?;
                let target = std::fs::read_link(&candidate)
                    .map_err(|e| unsafe_path(format!("{}: {e}", candidate.display())))?;
                if target.is_absolute() {
                    let inside = target.strip_prefix(&self.anchor).map_err(|_| {
                        unsafe_path(format!(
                            "symlink target {} is outside the trust anchor",
                            target.display()
                        ))
                    })?;
                    resolved.clone_from(&self.anchor);
                    for component in inside.components().rev() {
                        pending.push_front((component.as_os_str().to_owned(), true));
                    }
                } else {
                    for component in target.components().rev() {
                        if matches!(component, Component::RootDir | Component::Prefix(_)) {
                            return Err(unsafe_path("unsupported symlink target"));
                        }
                        pending.push_front((component.as_os_str().to_owned(), true));
                    }
                }
                continue;
            }
            if !meta.is_dir() {
                return Err(unsafe_path(format!(
                    "{} is not a directory",
                    candidate.display()
                )));
            }
            self.check_dir(&candidate, &meta)?;
            resolved = candidate;
        }
        Ok(resolved)
    }

    /// Resolve a child directory of an already-resolved directory, refusing a
    /// symlink and validating the directory itself.
    ///
    /// # Errors
    /// As [`Self::resolve_dir`], and unsafe when the child is a symlink or not a directory.
    pub fn child_dir(&self, parent: &Path, name: &str) -> Result<PathBuf, TrustError> {
        let path = parent.join(name);
        let meta = Self::lstat(&path)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(unsafe_path(format!(
                "{} must be a real directory",
                path.display()
            )));
        }
        self.check_dir(&path, &meta)?;
        Ok(path)
    }

    /// True for a regular, non-symlink file (a stray entry rather than a skill directory).
    #[must_use]
    pub fn is_plain_file(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
    }

    /// Names of the entries of a trusted, already-validated directory, sorted.
    ///
    /// # Errors
    /// Unsafe when the directory cannot be listed.
    pub fn list_names(dir: &Path) -> Result<Vec<String>, TrustError> {
        let mut names = Vec::new();
        for entry in
            std::fs::read_dir(dir).map_err(|e| unsafe_path(format!("{}: {e}", dir.display())))?
        {
            let entry = entry.map_err(|e| unsafe_path(format!("{}: {e}", dir.display())))?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(names)
    }

    /// Read a regular file directly inside an already-resolved directory.
    ///
    /// The leaf must not be a symlink. The file is opened once without
    /// following links and without blocking; the opened handle is validated
    /// (regular, trusted owner, not group/world-writable) and read through the
    /// size cap, so a substitution after the check cannot change what is read.
    ///
    /// # Errors
    /// [`TrustError::Missing`] when absent; unsafe for any violation.
    pub fn read_file(&self, dir: &Path, name: &str, max_bytes: u64) -> Result<String, TrustError> {
        let path = dir.join(name);
        let before = Self::lstat(&path)?;
        if before.file_type().is_symlink() || !before.is_file() {
            return Err(unsafe_path(format!(
                "{} must be a regular file",
                path.display()
            )));
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|e| unsafe_path(format!("{}: {e}", path.display())))?;
        let meta = file
            .metadata()
            .map_err(|e| unsafe_path(format!("{}: {e}", path.display())))?;
        if !meta.is_file() {
            return Err(unsafe_path(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        self.check_owner(&path, &meta)?;
        if meta.mode() & UNSAFE_MODE_BITS != 0 {
            return Err(unsafe_path(format!(
                "{} is group- or world-writable",
                path.display()
            )));
        }
        let mut bytes = Vec::new();
        file.take(max_bytes + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| unsafe_path(format!("{}: {e}", path.display())))?;
        if u64::try_from(bytes.len()).map_or(true, |len| len > max_bytes) {
            return Err(unsafe_path(format!(
                "{} exceeds {max_bytes} bytes",
                path.display()
            )));
        }
        String::from_utf8(bytes)
            .map_err(|_| unsafe_path(format!("{} is not UTF-8", path.display())))
    }

    fn lstat(path: &Path) -> Result<std::fs::Metadata, TrustError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(meta),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(TrustError::Missing),
            Err(e) => Err(unsafe_path(format!("{}: {e}", path.display()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn mode(path: &Path, bits: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
    }

    fn uid() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        anchor: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let anchor = tmp.path().canonicalize().unwrap();
            mode(&anchor, 0o700);
            Self { _tmp: tmp, anchor }
        }

        fn dir(&self, rel: &str) -> PathBuf {
            let path = self.anchor.join(rel);
            std::fs::create_dir_all(&path).unwrap();
            let mut cursor = path.clone();
            while cursor != self.anchor {
                mode(&cursor, 0o755);
                cursor.pop();
            }
            path
        }

        fn trust(&self) -> PathTrust {
            PathTrust::anchored(&self.anchor, vec![uid()])
        }
    }

    #[test]
    fn trusted_chain_resolves_and_reads() {
        let f = Fixture::new();
        let dir = f.dir("a/b/phoenix-ide");
        std::fs::write(dir.join("x.toml"), "hi").unwrap();
        mode(&dir.join("x.toml"), 0o600);
        let trust = f.trust();
        let resolved = trust.resolve_dir(&dir).unwrap();
        assert_eq!(trust.read_file(&resolved, "x.toml", 64).unwrap(), "hi");
    }

    #[test]
    fn writable_parents_are_rejected_at_every_level() {
        for (writable, bits) in [
            ("a/b/phoenix-ide", 0o770),
            ("a/b/phoenix-ide", 0o707),
            ("a/b", 0o775),
            ("a", 0o777),
            ("a", 0o1777),
        ] {
            let f = Fixture::new();
            let dir = f.dir("a/b/phoenix-ide");
            std::fs::write(dir.join("x.toml"), "hi").unwrap();
            mode(&dir.join("x.toml"), 0o600);
            mode(&f.anchor.join(writable), bits);
            let err = f.trust().resolve_dir(&dir).unwrap_err();
            assert!(
                matches!(&err, TrustError::Unsafe(reason) if reason.contains("writable")),
                "{writable} {bits:o}: {err:?}"
            );
        }
    }

    #[test]
    fn untrusted_owner_is_rejected() {
        let f = Fixture::new();
        let dir = f.dir("a");
        let trust = PathTrust::anchored(&f.anchor, vec![uid().wrapping_add(1)]);
        // The anchor itself is owned by an untrusted uid.
        assert!(matches!(
            trust.resolve_dir(&dir),
            Err(TrustError::Unsafe(_))
        ));
    }

    #[test]
    fn file_checks_use_the_opened_handle() {
        let f = Fixture::new();
        let dir = f.dir("d");
        let path = dir.join("x.toml");
        std::fs::write(&path, "hi").unwrap();
        let trust = f.trust();
        mode(&path, 0o664);
        assert!(matches!(
            trust.read_file(&dir, "x.toml", 64),
            Err(TrustError::Unsafe(_))
        ));
        mode(&path, 0o666);
        assert!(matches!(
            trust.read_file(&dir, "x.toml", 64),
            Err(TrustError::Unsafe(_))
        ));
        mode(&path, 0o600);
        assert!(matches!(
            trust.read_file(&dir, "x.toml", 1),
            Err(TrustError::Unsafe(_))
        ));
        std::fs::write(dir.join("bad.toml"), [0xff, 0xfe]).unwrap();
        mode(&dir.join("bad.toml"), 0o600);
        assert!(matches!(
            trust.read_file(&dir, "bad.toml", 64),
            Err(TrustError::Unsafe(_))
        ));
        assert_eq!(
            trust.read_file(&dir, "none.toml", 64),
            Err(TrustError::Missing)
        );
    }

    #[test]
    fn leaf_symlinks_fifos_and_directories_are_not_regular_files() {
        let f = Fixture::new();
        let dir = f.dir("d");
        let real = f.dir("elsewhere");
        std::fs::write(real.join("x.toml"), "hi").unwrap();
        mode(&real.join("x.toml"), 0o600);
        symlink(real.join("x.toml"), dir.join("link.toml")).unwrap();
        let trust = f.trust();
        assert!(matches!(
            trust.read_file(&dir, "link.toml", 64),
            Err(TrustError::Unsafe(_))
        ));
        std::fs::create_dir(dir.join("sub.toml")).unwrap();
        assert!(matches!(
            trust.read_file(&dir, "sub.toml", 64),
            Err(TrustError::Unsafe(_))
        ));
        let fifo = std::ffi::CString::new(dir.join("fifo.toml").to_str().unwrap()).unwrap();
        // SAFETY: valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            trust.read_file(&dir, "fifo.toml", 64),
            Err(TrustError::Unsafe(_))
        ));
    }

    #[test]
    fn symlinked_root_is_accepted_only_with_a_fully_trusted_chain() {
        let f = Fixture::new();
        let target = f.dir("dotfiles/phoenix-ide");
        std::fs::write(target.join("x.toml"), "hi").unwrap();
        mode(&target.join("x.toml"), 0o600);
        let home = f.dir("home/.config");
        symlink("../../dotfiles/phoenix-ide", home.join("phoenix-ide")).unwrap();
        let trust = f.trust();
        let resolved = trust.resolve_dir(&home.join("phoenix-ide")).unwrap();
        assert_eq!(resolved, target);
        assert_eq!(trust.read_file(&resolved, "x.toml", 64).unwrap(), "hi");

        // (c) group-writable ancestor of the target
        mode(&f.anchor.join("dotfiles"), 0o775);
        assert!(matches!(
            trust.resolve_dir(&home.join("phoenix-ide")),
            Err(TrustError::Unsafe(_))
        ));
        mode(&f.anchor.join("dotfiles"), 0o755);

        // (d) the link sits in a writable directory
        mode(&home, 0o777);
        assert!(matches!(
            trust.resolve_dir(&home.join("phoenix-ide")),
            Err(TrustError::Unsafe(_))
        ));
    }

    #[test]
    fn symlink_to_an_untrusted_target_or_outside_the_anchor_is_rejected() {
        let f = Fixture::new();
        let home = f.dir("home");
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), home.join("out")).unwrap();
        let trust = f.trust();
        assert!(matches!(
            trust.resolve_dir(&home.join("out")),
            Err(TrustError::Unsafe(_))
        ));
        symlink("../../../../..", home.join("up")).unwrap();
        assert!(matches!(
            trust.resolve_dir(&home.join("up")),
            Err(TrustError::Unsafe(_))
        ));
        symlink("loop", home.join("loop")).unwrap();
        assert!(matches!(
            trust.resolve_dir(&home.join("loop")),
            Err(TrustError::Unsafe(_))
        ));
    }

    #[test]
    fn relative_or_foreign_paths_are_rejected() {
        let f = Fixture::new();
        let trust = f.trust();
        assert!(matches!(
            trust.resolve_dir(Path::new("relative/x")),
            Err(TrustError::Unsafe(_))
        ));
        assert!(matches!(
            trust.resolve_dir(Path::new("/definitely/elsewhere")),
            Err(TrustError::Unsafe(_))
        ));
    }

    #[test]
    fn child_directories_may_not_be_symlinks() {
        let f = Fixture::new();
        let root = f.dir("r");
        let real = f.dir("real");
        symlink(&real, root.join("coordinator-skills")).unwrap();
        assert!(matches!(
            f.trust().child_dir(&root, "coordinator-skills"),
            Err(TrustError::Unsafe(_))
        ));
        assert_eq!(f.trust().child_dir(&root, "none"), Err(TrustError::Missing));
    }
}
