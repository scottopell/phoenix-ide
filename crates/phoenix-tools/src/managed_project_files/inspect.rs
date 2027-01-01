use std::ffi::{CStr, CString};
use std::fs::{File, Metadata};
use std::io::{self, Read};
#[cfg(target_os = "linux")]
use std::mem::size_of;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::Path;

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
pub use darwin::{constrained, inspect as stat_beneath};

/// Whether the platform provides the inspection lookup primitives.
#[must_use]
pub fn available() -> bool {
    #[cfg(target_os = "macos")]
    {
        darwin::available()
    }
    #[cfg(target_os = "linux")]
    {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| probe_linux().is_ok())
    }
}

const LIMIT: u64 = 128 * 1024;
const MAX_ENTRIES: usize = 500;

#[derive(serde::Serialize)]
struct Entry {
    name: String,
    directory: bool,
}

fn invalid_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected a visible checkout-relative path",
    )
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.chars().any(char::is_control)
}

fn valid_relative(path: &str) -> bool {
    path.len() <= 2048 && path.split('/').count() <= 32 && path.split('/').all(valid_name)
}

fn denied() -> io::Error {
    io::Error::from(io::ErrorKind::PermissionDenied)
}

fn opened(fd: libc::c_int) -> io::Result<File> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful open returns a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Open a checkout-relative descriptor without following links.
/// On Linux, `within_root` also disallows mount crossings.
///
/// # Errors
/// Returns the lookup error if the path cannot be opened with these constraints.
#[cfg(target_os = "linux")]
pub fn constrained(
    root: &File,
    path: &CStr,
    directory: bool,
    within_root: bool,
) -> io::Result<File> {
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    const NO_XDEV: u64 = 0x01;
    const NO_SYMLINKS: u64 = 0x04;
    const BENEATH: u64 = 0x08;
    let how = OpenHow {
        flags: u64::try_from(
            libc::O_PATH | libc::O_CLOEXEC | if directory { libc::O_DIRECTORY } else { 0 },
        )
        .map_err(|_| denied())?,
        mode: 0,
        resolve: BENEATH | NO_SYMLINKS | if within_root { NO_XDEV } else { 0 },
    };
    // SAFETY: the C string and Linux open_how struct live through the syscall.
    let result = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            &raw const how,
            size_of::<OpenHow>(),
        )
    };
    opened(libc::c_int::try_from(result).map_err(|_| denied())?)
}

#[cfg(target_os = "linux")]
fn probe_linux() -> io::Result<()> {
    let proc_fds = File::open("/proc/self/fd")?;
    let pinned = constrained(&proc_fds, c".", true, true)?;
    let reopened = readable(&pinned)?;
    if !same(&proc_fds.metadata()?, &reopened.metadata()?) {
        return Err(denied());
    }
    let fd_name = CString::new(pinned.as_raw_fd().to_string())?;
    if !matches!(constrained(&proc_fds, c"..", true, true), Err(error) if error.raw_os_error() == Some(libc::EXDEV))
        || !matches!(constrained(&proc_fds, &fd_name, true, true), Err(error) if error.raw_os_error() == Some(libc::ELOOP))
    {
        return Err(denied());
    }
    Ok(())
}

/// Whether both metadata snapshots identify the same filesystem object.
#[must_use]
pub fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Open a captured directory without following links and verify its device and inode.
///
/// # Errors
/// Refuses a mismatched identity or a failed confined open or Darwin open probe.
pub fn pin_root(root: &Path, identity: &str) -> io::Result<File> {
    let slash = File::open("/")?;
    let path = root.strip_prefix(Path::new("/")).map_err(|_| denied())?;
    if path.as_os_str().is_empty() {
        return Err(denied());
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    let fd = constrained(&slash, &path, true, false)?;
    let m = fd.metadata()?;
    if !m.is_dir() || format!("{}:{}", m.dev(), m.ino()) != identity {
        return Err(denied());
    }
    #[cfg(target_os = "macos")]
    darwin::verify_open_pin(&fd, &m)?;
    Ok(fd)
}

#[cfg(target_os = "linux")]
use self::pin_root as pin;

#[cfg(target_os = "macos")]
fn pin(root: &Path, identity: &str) -> io::Result<File> {
    let fd = pin_root(root, identity)?;
    darwin::verify_stat_pin(&fd)?;
    Ok(fd)
}

/// Reopen a Linux lookup descriptor for reading, verifying the same physical object.
///
/// # Errors
/// Refuses a failed reopen or identity mismatch.
#[cfg(target_os = "linux")]
pub fn readable(fd: &File) -> io::Result<File> {
    let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let read = File::open(path)?;
    if !same(&fd.metadata()?, &read.metadata()?) {
        return Err(denied());
    }
    Ok(read)
}

/// Inspect one directory or read bounded UTF-8 text below a pinned checkout.
///
/// # Errors
/// Refuses unconfined, stale, unsupported or oversized lookups.
pub fn contents(
    root: &Path,
    identity: &str,
    relative: &str,
    text: bool,
    excluded: &[(u64, u64)],
) -> io::Result<String> {
    if !available() {
        return Err(io::Error::from(io::ErrorKind::Unsupported));
    }
    if (!relative.is_empty() && !valid_relative(relative)) || (text && relative.is_empty()) {
        return Err(invalid_path());
    }
    let fd = pin(root, identity)?;
    let root_meta = fd.metadata()?;
    check_identity(&root_meta, &root_meta, excluded)?;
    let components = if relative.is_empty() {
        vec!["."]
    } else {
        relative.split('/').collect::<Vec<_>>()
    };
    let (leaf, parents) = components.split_last().ok_or_else(invalid_path)?;
    let mut chain: Vec<(CString, File)> = Vec::with_capacity(parents.len());
    for component in parents {
        let parent = chain.last().map_or(&fd, |(_, child)| child);
        let name = CString::new(*component)?;
        let child = constrained(parent, &name, true, true)?;
        check_identity(&child.metadata()?, &root_meta, excluded)?;
        chain.push((name, child));
    }
    let leaf = CString::new(*leaf)?;
    let parent = chain.last().map_or(&fd, |(_, child)| child);
    #[cfg(target_os = "macos")]
    let preflight = if text {
        let at_parent = darwin::inspect(parent, &leaf)?;
        let key = darwin::text_preflight(&at_parent, &root_meta, excluded)?;
        // Check the complete path as well before the independently confined open.
        let full = CString::new(relative)?;
        if darwin::text_preflight(&darwin::inspect(&fd, &full)?, &root_meta, excluded)? != key {
            return Err(denied());
        }
        Some(key)
    } else {
        None
    };
    let object = constrained(parent, &leaf, !text, true)?;
    let meta = object.metadata()?;
    check_identity(&meta, &root_meta, excluded)?;
    #[cfg(target_os = "macos")]
    if let Some(key) = preflight {
        darwin::verify_text_descriptor(key, &meta)?;
    }
    let relative = CString::new(if relative.is_empty() { "." } else { relative })?;
    let validate = || {
        pin(root, identity)?;
        verify_binding(&fd, &chain, &relative, &meta, text)
    };
    validate()?;
    let result = if text {
        if !safe_file(&meta) || meta.len() > LIMIT {
            return Err(io::Error::other("unsupported checkout text"));
        }
        #[cfg(target_os = "linux")]
        let read = readable(&object)?;
        #[cfg(target_os = "macos")]
        let read = &object;
        let mut bytes = Vec::new();
        read.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT || !safe_file(&object.metadata()?) {
            return Err(io::Error::other("unsupported checkout text"));
        }
        let text =
            String::from_utf8(bytes).map_err(|_| io::Error::other("unsupported checkout text"))?;
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(io::Error::other("unsupported checkout text"));
        }
        text
    } else {
        let json =
            serde_json::to_string(&entries(&object, &meta, excluded)?).map_err(io::Error::other)?;
        if json.len() as u64 > LIMIT {
            return Err(io::Error::other("checkout listing exceeds output limit"));
        }
        json
    };
    validate()?;
    Ok(result)
}

// Confirm the retained chain still names the same directories from the pinned root.
// The full-path lookup also requires the selected object to remain beneath that root.
fn verify_binding(
    root: &File,
    chain: &[(CString, File)],
    relative: &CStr,
    object: &Metadata,
    text: bool,
) -> io::Result<()> {
    let mut parent = root;
    for (name, child) in chain {
        let current = constrained(parent, name, true, true)?;
        if !same(&current.metadata()?, &child.metadata()?) {
            return Err(denied());
        }
        parent = child;
    }
    #[cfg(target_os = "macos")]
    if text {
        let stat = darwin::inspect(root, relative)?;
        if darwin::identity(&stat) != Some((object.dev(), object.ino()))
            || stat.st_mode & libc::S_IFMT != libc::S_IFREG
            || stat.st_nlink != 1
        {
            return Err(denied());
        }
        return Ok(());
    }
    let current = constrained(root, relative, !text, true)?.metadata()?;
    if !same(&current, object) || text && !safe_file(&current) {
        return Err(denied());
    }
    Ok(())
}

fn check_identity(meta: &Metadata, root: &Metadata, excluded: &[(u64, u64)]) -> io::Result<()> {
    if meta.dev() != root.dev() || excluded.contains(&(meta.dev(), meta.ino())) {
        return Err(denied());
    }
    Ok(())
}

/// Whether the descriptor names a regular file with exactly one hard link.
#[must_use]
pub fn safe_file(meta: &Metadata) -> bool {
    meta.is_file() && meta.nlink() == 1
}

struct Directory(*mut libc::DIR);
impl Drop for Directory {
    fn drop(&mut self) {
        // SAFETY: this guard exclusively owns the directory stream.
        unsafe { libc::closedir(self.0) };
    }
}

fn entries(fd: &File, meta: &Metadata, excluded: &[(u64, u64)]) -> Result<Vec<Entry>, io::Error> {
    use std::os::fd::IntoRawFd;
    #[cfg(target_os = "linux")]
    let read = readable(fd)?;
    #[cfg(target_os = "macos")]
    let read = constrained(fd, c".", true, true)?;
    if !same(meta, &read.metadata()?) {
        return Err(denied());
    }
    let raw = read.into_raw_fd();
    // SAFETY: fdopendir takes ownership only on success.
    let dir = unsafe { libc::fdopendir(raw) };
    if dir.is_null() {
        drop(opened(raw));
        return Err(denied());
    }
    let dir = Directory(dir);
    let mut result = Vec::new();
    for _ in 0..MAX_ENTRIES {
        #[cfg(target_os = "linux")]
        let errno = unsafe { libc::__errno_location() };
        #[cfg(target_os = "macos")]
        let errno = unsafe { libc::__error() };
        // SAFETY: errno belongs to this thread; the entry lives until the next readdir.
        let entry = unsafe {
            *errno = 0;
            libc::readdir(dir.0)
        };
        if entry.is_null() {
            if unsafe { *errno } != 0 {
                return Err(denied());
            }
            result.sort_by(|a: &Entry, b: &Entry| {
                b.directory
                    .cmp(&a.directory)
                    .then_with(|| a.name.cmp(&b.name))
            });
            return Ok(result);
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let Ok(label) = name.to_str() else {
            continue;
        };
        if !valid_name(label) {
            continue;
        }
        // Inspect the entry using the same confinement as a direct lookup.
        #[cfg(target_os = "linux")]
        let Ok(child) = constrained(fd, name, false, true).and_then(|file| file.metadata()) else {
            continue;
        };
        #[cfg(target_os = "linux")]
        if check_identity(&child, meta, excluded).is_ok() && (child.is_dir() || safe_file(&child)) {
            result.push(Entry {
                name: label.to_owned(),
                directory: child.is_dir(),
            });
        }
        #[cfg(target_os = "macos")]
        if let Ok(stat) = darwin::inspect(fd, name) {
            let kind = stat.st_mode & libc::S_IFMT;
            if darwin::identity(&stat)
                .is_some_and(|key| key.0 == meta.dev() && !excluded.contains(&key))
                && (kind == libc::S_IFDIR || kind == libc::S_IFREG && stat.st_nlink == 1)
            {
                result.push(Entry {
                    name: label.into(),
                    directory: kind == libc::S_IFDIR,
                });
            }
        }
    }
    Err(io::Error::other("checkout directory exceeds scan limit"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn refuses_outside_non_text_oversized_protected_and_stale_paths() {
        if !available() {
            eprintln!("SKIP: checkout inspection kernel capabilities unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("checkout");
        let outside = root.with_file_name("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("lib.rs"), "outside").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "checkout").unwrap();
        let meta = fs::metadata(&root).unwrap();
        let pinned = format!("{}:{}", meta.dev(), meta.ino());
        fs::write(root.join("src/binary"), [0xff]).unwrap();
        fs::write(
            root.join("src/large"),
            vec![b'x'; usize::try_from(LIMIT).unwrap() + 1],
        )
        .unwrap();
        symlink(&outside, root.join("alias")).unwrap();
        symlink(outside.join("lib.rs"), root.join("src/link")).unwrap();
        fs::hard_link(outside.join("lib.rs"), root.join("src/hard-link")).unwrap();
        for path in [
            "../outside/lib.rs",
            "/etc/passwd",
            "src/../src/lib.rs",
            "alias/lib.rs",
            "src/link",
            "src/hard-link",
            "src/binary",
            "src/large",
        ] {
            assert!(contents(&root, &pinned, path, true, &[]).is_err(), "{path}");
        }
        let src = fs::metadata(root.join("src")).unwrap();
        let excluded = [(src.dev(), src.ino())];
        assert!(contents(&root, &pinned, "src/lib.rs", true, &excluded).is_err());
        assert!(contents(&root, &pinned, "src", false, &excluded).is_err());
        assert_eq!(
            contents(&root, &pinned, "", false, &excluded).unwrap(),
            "[]"
        );
        assert_eq!(
            contents(&root, &pinned, "src/lib.rs", true, &[]).unwrap(),
            "checkout"
        );
        fs::rename(&root, root.with_file_name("old-checkout")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "replacement").unwrap();
        assert!(contents(&root, &pinned, "src/lib.rs", true, &[]).is_err());
    }

    #[test]
    fn refuses_changed_parent_even_if_the_leaf_identity_is_unchanged() {
        if !available() {
            eprintln!("SKIP: checkout inspection kernel capabilities unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "checkout").unwrap();
        let root_fd = File::open(&root).unwrap();
        let src = constrained(&root_fd, c"src", true, true).unwrap();
        let object = constrained(&src, c"lib.rs", false, true)
            .unwrap()
            .metadata()
            .unwrap();
        let chain = [(CString::new("src").unwrap(), src)];
        assert!(verify_binding(&root_fd, &chain, c"src/lib.rs", &object, true).is_ok());
        fs::rename(root.join("src"), root.join("old-src")).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::rename(root.join("old-src/lib.rs"), root.join("src/lib.rs")).unwrap();
        assert!(same(
            &object,
            &fs::metadata(root.join("src/lib.rs")).unwrap()
        ));
        assert!(verify_binding(&root_fd, &chain, c"src/lib.rs", &object, true).is_err());
    }

    #[test]
    fn listing_scan_budget_includes_hidden_entries() {
        if !available() {
            eprintln!("SKIP: checkout inspection kernel capabilities unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let meta = fs::metadata(&root).unwrap();
        let pinned = format!("{}:{}", meta.dev(), meta.ino());
        assert_eq!(contents(&root, &pinned, "", false, &[]).unwrap(), "[]");
        for index in 0..MAX_ENTRIES {
            fs::write(root.join(format!(".hidden-{index}")), "").unwrap();
        }
        assert!(contents(&root, &pinned, "", false, &[]).is_err());
    }
}
