use std::mem::MaybeUninit;
use std::sync::OnceLock;

use std::os::{fd::AsRawFd, unix::fs::MetadataExt};

use super::{denied, io, opened, safe_file, same, CStr, File, Metadata, LIMIT};

// Darwin ABI values shared with the browser explorer. Availability is probed,
// not inferred from the headers used to build Phoenix or from the OS version.
const O_RESOLVE_BENEATH: libc::c_int = 0x1000;
const AT_RESOLVE_BENEATH: libc::c_int = 0x2000;
const AT_SYMLINK_NOFOLLOW_ANY: libc::c_int = 0x0800;
const ENOTCAPABLE: libc::c_int = 107;

/// Open a checkout-relative descriptor without following links.
/// Darwin callers separately check the returned descriptor's device.
///
/// # Errors
/// Returns the lookup error if the path cannot be opened with these constraints.
pub fn constrained(
    root: &File,
    path: &CStr,
    directory: bool,
    _within_root: bool,
) -> io::Result<File> {
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | O_RESOLVE_BENEATH
        | libc::O_NOFOLLOW_ANY
        | libc::O_NONBLOCK
        | libc::O_NOCTTY
        | if directory { libc::O_DIRECTORY } else { 0 };
    // SAFETY: path is a C string and root remains open throughout openat.
    opened(unsafe { libc::openat(root.as_raw_fd(), path.as_ptr(), flags) })
}

/// Stat beneath a directory without following links. A final link may be returned as a link.
///
/// # Errors
/// Returns the lookup error if the path cannot be statted with these constraints.
pub fn inspect(root: &File, path: &CStr) -> io::Result<libc::stat> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: stat is initialized by fstatat on success.
    if unsafe {
        libc::fstatat(
            root.as_raw_fd(),
            path.as_ptr(),
            stat.as_mut_ptr(),
            AT_RESOLVE_BENEATH | AT_SYMLINK_NOFOLLOW_ANY,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { stat.assume_init() })
}

pub(super) fn identity(stat: &libc::stat) -> Option<(u64, u64)> {
    Some((u64::try_from(stat.st_dev).ok()?, stat.st_ino))
}

pub(super) fn text_preflight(
    stat: &libc::stat,
    root: &Metadata,
    excluded: &[(u64, u64)],
) -> io::Result<(u64, u64)> {
    let key = identity(stat).ok_or_else(denied)?;
    if key.0 != root.dev()
        || excluded.contains(&key)
        || stat.st_mode & libc::S_IFMT != libc::S_IFREG
        || stat.st_nlink != 1
        || !u64::try_from(stat.st_size).is_ok_and(|size| size <= LIMIT)
    {
        return Err(denied());
    }
    Ok(key)
}

pub(super) fn verify_text_descriptor(key: (u64, u64), meta: &Metadata) -> io::Result<()> {
    if key != (meta.dev(), meta.ino()) || !safe_file(meta) || meta.len() > LIMIT {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn verify_open_pin(dir: &File, metadata: &Metadata) -> io::Result<()> {
    let dot = constrained(dir, c".", true, true)?;
    if !same(metadata, &dot.metadata()?)
        || !refused_with(constrained(dir, c"..", true, true), ENOTCAPABLE)
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn verify_stat_pin(dir: &File) -> io::Result<()> {
    if !refused_with(inspect(dir, c".."), ENOTCAPABLE) {
        return Err(denied());
    }
    Ok(())
}

fn refused_with<T>(result: io::Result<T>, errno: libc::c_int) -> bool {
    matches!(result, Err(error) if error.raw_os_error() == Some(errno))
}

fn verify_symlink_refusal(root: &File, link: &CStr, through_link: &CStr) -> io::Result<()> {
    // fstatat can report the final link itself; traversing it must fail.
    if !refused_with(constrained(root, link, true, true), libc::ELOOP)
        || inspect(root, link)?.st_mode & libc::S_IFMT != libc::S_IFLNK
        || !refused_with(constrained(root, through_link, true, true), libc::ELOOP)
        || !refused_with(inspect(root, through_link), libc::ELOOP)
    {
        return Err(denied());
    }
    Ok(())
}

fn probe() -> io::Result<()> {
    // /var is a system symlink on Darwin. If that witness or the known
    // directory is unavailable, do not advertise inspection.
    std::fs::read_link("/var")?;
    let slash = File::open("/")?;
    let private = constrained(&slash, c"private", true, false)?;
    let metadata = private.metadata()?;
    verify_open_pin(&private, &metadata)?;
    verify_stat_pin(&private)?;
    let dot = inspect(&private, c".")?;
    if identity(&dot) != Some((metadata.dev(), metadata.ino())) {
        return Err(denied());
    }
    verify_symlink_refusal(&slash, c"var", c"var/.")
}

pub(super) fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| probe().is_ok())
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStrExt;

    use super::*;

    #[test]
    fn preflight_refuses_fifo_and_descriptor_verification_refuses_replacement() {
        if !available() {
            eprintln!("SKIP: Darwin checkout confinement unavailable");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = File::open(tmp.path()).unwrap();
        let root_meta = root.metadata().unwrap();
        let path = tmp.path().canonicalize().unwrap().join("pipe");
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: path is an absolute C string in a disposable directory.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let named_pipe = inspect(&root, c"pipe").unwrap();
        assert_eq!(named_pipe.st_mode & libc::S_IFMT, libc::S_IFIFO);
        assert!(text_preflight(&named_pipe, &root_meta, &[]).is_err());

        let path = tmp.path().join("file");
        std::fs::write(&path, "first").unwrap();
        let initial = text_preflight(&inspect(&root, c"file").unwrap(), &root_meta, &[]).unwrap();
        std::fs::rename(&path, tmp.path().join("old")).unwrap();
        std::fs::write(&path, "replacement").unwrap();
        let actual = constrained(&root, c"file", false, true)
            .unwrap()
            .metadata()
            .unwrap();
        assert!(verify_text_descriptor(initial, &actual).is_err());

        std::fs::create_dir(tmp.path().join("src")).unwrap();
        std::fs::write(tmp.path().join("src/lib.rs"), "source").unwrap();
        std::os::unix::fs::symlink("src", tmp.path().join("alias")).unwrap();
        verify_symlink_refusal(&root, c"alias", c"alias/.").unwrap();
        std::os::unix::fs::symlink("src/lib.rs", tmp.path().join("link.rs")).unwrap();
        let final_link = inspect(&root, c"link.rs").unwrap();
        assert_eq!(final_link.st_mode & libc::S_IFMT, libc::S_IFLNK);
        assert!(text_preflight(&final_link, &root_meta, &[]).is_err());
        assert!(refused_with(
            constrained(&root, c"link.rs", false, true),
            libc::ELOOP
        ));
        assert!(refused_with(
            constrained(&root, c"alias/lib.rs", false, true),
            libc::ELOOP
        ));
        assert!(refused_with(inspect(&root, c"alias/lib.rs"), libc::ELOOP));
        let source = inspect(&root, c"src/lib.rs").unwrap();
        let key = text_preflight(&source, &root_meta, &[]).unwrap();
        let source = constrained(&root, c"src/lib.rs", false, true).unwrap();
        verify_text_descriptor(key, &source.metadata().unwrap()).unwrap();
    }

    #[test]
    fn probe_does_not_accept_success_or_an_unknown_error_as_enforcement() {
        assert!(!refused_with(Ok(()), ENOTCAPABLE));
        assert!(!refused_with(
            Err::<(), _>(io::Error::from_raw_os_error(libc::EINVAL)),
            ENOTCAPABLE
        ));
        assert!(refused_with(
            Err::<(), _>(io::Error::from_raw_os_error(ENOTCAPABLE)),
            ENOTCAPABLE
        ));
    }
}
