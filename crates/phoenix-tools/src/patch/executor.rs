//! Effect execution for real filesystem operations

use super::types::PatchEffect;
use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// Failure returned by [`execute_effects`], distinguishing whether the target
/// file replacement had already been published via `rename` before the failure.
#[derive(Debug)]
pub enum ExecuteEffectError {
    /// Failed before the atomic `rename`; the target file was not modified.
    BeforeCommit(io::Error),
    /// The atomic `rename` already published the new file content on disk,
    /// but subsequent directory durability synchronization failed.
    DurabilitySyncFailed(io::Error),
}

impl fmt::Display for ExecuteEffectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BeforeCommit(err) => write!(f, "{err}"),
            Self::DurabilitySyncFailed(err) => {
                write!(f, "file written but durability sync failed: {err}")
            }
        }
    }
}

impl std::error::Error for ExecuteEffectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BeforeCommit(err) | Self::DurabilitySyncFailed(err) => Some(err),
        }
    }
}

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

const MAX_SYMLINK_HOPS: usize = 40;

/// Resolve symlink targets (including multi-hop dangling symlink chains) so
/// atomic rename writes the final target path instead of replacing any symlink
/// along the chain (preserving `fs::write` symlink semantics).
fn resolve_write_target(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link_target = fs::read_link(&current)?;
                current = if link_target.is_absolute() {
                    link_target
                } else {
                    current
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."))
                        .join(link_target)
                };
            }
            Ok(_) => return Ok(current),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(e) => return Err(e),
        }
    }
    #[cfg(unix)]
    {
        Err(io::Error::from_raw_os_error(libc::ELOOP))
    }
    #[cfg(not(unix))]
    {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many levels of symbolic links",
        ))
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

#[cfg(target_os = "linux")]
struct AccessAcl(Vec<u8>);

#[cfg(target_os = "linux")]
fn read_access_acl(path: &Path) -> io::Result<Option<AccessAcl>> {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt as _;

    const ACL_ATTR: &CStr = c"system.posix_acl_access";
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;

    let is_absent_or_unsupported =
        |raw: Option<i32>| matches!(raw, Some(libc::ENODATA | libc::ENOTSUP | libc::ENOENT));

    loop {
        let len =
            unsafe { libc::getxattr(c_path.as_ptr(), ACL_ATTR.as_ptr(), std::ptr::null_mut(), 0) };
        if len < 0 {
            let err = io::Error::last_os_error();
            if is_absent_or_unsupported(err.raw_os_error()) {
                return Ok(None);
            }
            return Err(err);
        }
        if len == 0 {
            return Ok(None);
        }

        let mut buf = vec![0u8; usize::try_from(len).unwrap_or(0)];
        let got = unsafe {
            libc::getxattr(
                c_path.as_ptr(),
                ACL_ATTR.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if got < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ERANGE) {
                continue;
            }
            if is_absent_or_unsupported(err.raw_os_error()) {
                return Ok(None);
            }
            return Err(err);
        }
        buf.truncate(usize::try_from(got).unwrap_or(0));
        return Ok(Some(AccessAcl(buf)));
    }
}

#[cfg(target_os = "linux")]
fn apply_access_acl(file: &fs::File, acl: &AccessAcl) -> io::Result<()> {
    use std::ffi::CStr;
    use std::os::fd::AsRawFd as _;

    const ACL_ATTR: &CStr = c"system.posix_acl_access";
    let rc = unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            ACL_ATTR.as_ptr(),
            acl.0.as_ptr().cast(),
            acl.0.len(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn clear_access_acl(file: &fs::File) -> io::Result<()> {
    use std::ffi::CStr;
    use std::os::fd::AsRawFd as _;

    const ACL_ATTR: &CStr = c"system.posix_acl_access";
    let rc = unsafe { libc::fremovexattr(file.as_raw_fd(), ACL_ATTR.as_ptr()) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)) {
            return Ok(());
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
struct AccessAcl(std::ptr::NonNull<libc::c_void>);

#[cfg(target_os = "macos")]
impl Drop for AccessAcl {
    fn drop(&mut self) {
        unsafe extern "C" {
            fn acl_free(obj_p: *mut libc::c_void) -> libc::c_int;
        }
        unsafe {
            let _ = acl_free(self.0.as_ptr());
        }
    }
}

#[cfg(target_os = "macos")]
fn read_access_acl(path: &Path) -> io::Result<Option<AccessAcl>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
    unsafe extern "C" {
        fn acl_get_file(path_p: *const libc::c_char, acl_type: libc::c_int) -> *mut libc::c_void;
    }

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let ptr = unsafe { acl_get_file(c_path.as_ptr(), ACL_TYPE_EXTENDED) };
    if let Some(non_null) = std::ptr::NonNull::new(ptr) {
        return Ok(Some(AccessAcl(non_null)));
    }
    let err = io::Error::last_os_error();
    if matches!(
        err.raw_os_error(),
        Some(libc::ENOENT | libc::ENOTSUP | libc::EINVAL | libc::ENOATTR)
    ) {
        return Ok(None);
    }
    Err(err)
}

#[cfg(target_os = "macos")]
fn apply_access_acl(file: &fs::File, acl: &AccessAcl) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
    unsafe extern "C" {
        fn acl_set_fd_np(
            fd: libc::c_int,
            acl: *mut libc::c_void,
            acl_type: libc::c_int,
        ) -> libc::c_int;
    }

    let rc = unsafe { acl_set_fd_np(file.as_raw_fd(), acl.0.as_ptr(), ACL_TYPE_EXTENDED) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn clear_access_acl(file: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
    unsafe extern "C" {
        fn acl_init(count: libc::c_int) -> *mut libc::c_void;
        fn acl_set_fd_np(
            fd: libc::c_int,
            acl: *mut libc::c_void,
            acl_type: libc::c_int,
        ) -> libc::c_int;
    }

    let ptr = unsafe { acl_init(0) };
    let Some(non_null) = std::ptr::NonNull::new(ptr) else {
        return Err(io::Error::last_os_error());
    };
    let empty = AccessAcl(non_null);
    let rc = unsafe { acl_set_fd_np(file.as_raw_fd(), empty.0.as_ptr(), ACL_TYPE_EXTENDED) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) {
            return Ok(());
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct AccessAcl;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_access_acl(_path: &Path) -> io::Result<Option<AccessAcl>> {
    Ok(None)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn apply_access_acl(_file: &fs::File, _acl: &AccessAcl) -> io::Result<()> {
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn clear_access_acl(_file: &fs::File) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn preserve_ownership(file: &fs::File, existing: &fs::Metadata) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::MetadataExt as _;

    let staging = file.metadata()?;
    let owner_id = if staging.uid() == existing.uid() {
        libc::uid_t::MAX
    } else {
        existing.uid()
    };
    let group_id = if staging.gid() == existing.gid() {
        libc::gid_t::MAX
    } else {
        existing.gid()
    };
    if owner_id == libc::uid_t::MAX && group_id == libc::gid_t::MAX {
        return Ok(());
    }
    let rc = unsafe { libc::fchown(file.as_raw_fd(), owner_id, group_id) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(unix))]
fn preserve_ownership(_file: &fs::File, _existing: &fs::Metadata) -> io::Result<()> {
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn list_extended_attr_names(c_path: &std::ffi::CStr) -> io::Result<Vec<u8>> {
    loop {
        #[cfg(target_os = "linux")]
        let len = unsafe { libc::listxattr(c_path.as_ptr(), std::ptr::null_mut(), 0) };
        #[cfg(target_os = "macos")]
        let len = unsafe { libc::listxattr(c_path.as_ptr(), std::ptr::null_mut(), 0, 0) };
        if len < 0 {
            let err = io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(libc::ENOTSUP | libc::ENOENT)) {
                return Ok(Vec::new());
            }
            return Err(err);
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; usize::try_from(len).unwrap_or(0)];
        #[cfg(target_os = "linux")]
        let got = unsafe { libc::listxattr(c_path.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        #[cfg(target_os = "macos")]
        let got =
            unsafe { libc::listxattr(c_path.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if got < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ERANGE) {
                continue;
            }
            if matches!(err.raw_os_error(), Some(libc::ENOTSUP | libc::ENOENT)) {
                return Ok(Vec::new());
            }
            return Err(err);
        }
        buf.truncate(usize::try_from(got).unwrap_or(0));
        return Ok(buf);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_single_xattr(
    c_path: &std::ffi::CStr,
    c_name: &std::ffi::CStr,
) -> io::Result<Option<Vec<u8>>> {
    let is_missing = |raw: Option<i32>| -> bool {
        #[cfg(target_os = "linux")]
        {
            matches!(raw, Some(libc::ENODATA | libc::ENOTSUP | libc::ENOENT))
        }
        #[cfg(target_os = "macos")]
        {
            matches!(raw, Some(libc::ENOATTR | libc::ENOTSUP | libc::ENOENT))
        }
    };

    loop {
        #[cfg(target_os = "linux")]
        let vlen =
            unsafe { libc::getxattr(c_path.as_ptr(), c_name.as_ptr(), std::ptr::null_mut(), 0) };
        #[cfg(target_os = "macos")]
        let vlen = unsafe {
            libc::getxattr(
                c_path.as_ptr(),
                c_name.as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        if vlen < 0 {
            let err = io::Error::last_os_error();
            if is_missing(err.raw_os_error()) {
                return Ok(None);
            }
            return Err(err);
        }
        let mut vbuf = vec![0u8; usize::try_from(vlen).unwrap_or(0)];
        #[cfg(target_os = "linux")]
        let got = unsafe {
            libc::getxattr(
                c_path.as_ptr(),
                c_name.as_ptr(),
                vbuf.as_mut_ptr().cast(),
                vbuf.len(),
            )
        };
        #[cfg(target_os = "macos")]
        let got = unsafe {
            libc::getxattr(
                c_path.as_ptr(),
                c_name.as_ptr(),
                vbuf.as_mut_ptr().cast(),
                vbuf.len(),
                0,
                0,
            )
        };
        if got < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ERANGE) {
                continue;
            }
            if is_missing(err.raw_os_error()) {
                return Ok(None);
            }
            return Err(err);
        }
        vbuf.truncate(usize::try_from(got).unwrap_or(0));
        return Ok(Some(vbuf));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_extended_attrs(path: &Path) -> io::Result<Vec<(std::ffi::CString, Vec<u8>)>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let list_buf = list_extended_attr_names(&c_path)?;

    let mut attrs = Vec::new();
    for raw_name in list_buf.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        // ACL xattrs are preserved separately via read_access_acl / apply_access_acl.
        if matches!(
            raw_name,
            b"system.posix_acl_access" | b"system.posix_acl_default" | b"com.apple.system.Security"
        ) {
            continue;
        }
        let Ok(c_name) = CString::new(raw_name) else {
            continue;
        };
        if let Some(vbuf) = read_single_xattr(&c_path, &c_name)? {
            attrs.push((c_name, vbuf));
        }
    }
    Ok(attrs)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn apply_extended_attrs(file: &fs::File, attrs: &[(std::ffi::CString, Vec<u8>)]) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;

    for (name, value) in attrs {
        #[cfg(target_os = "linux")]
        let rc = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        #[cfg(target_os = "macos")]
        let rc = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        if rc != 0 {
            let err = io::Error::last_os_error();
            let raw = err.raw_os_error();
            let name_bytes = name.as_bytes();
            // Kernel-managed / privileged xattr namespaces (e.g. security.selinux on Linux,
            // com.apple.provenance / com.apple.macl on macOS) cannot be copied by unprivileged
            // processes; skip those while strictly propagating failures on user attributes.
            #[cfg(target_os = "linux")]
            let is_kernel_managed = !name_bytes.starts_with(b"user.");
            #[cfg(target_os = "macos")]
            let is_kernel_managed =
                matches!(name_bytes, b"com.apple.provenance" | b"com.apple.macl");
            if is_kernel_managed && matches!(raw, Some(libc::EPERM | libc::EACCES | libc::ENOTSUP))
            {
                continue;
            }
            return Err(err);
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_extended_attrs(_path: &Path) -> io::Result<Vec<(std::ffi::CString, Vec<u8>)>> {
    Ok(Vec::new())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn apply_extended_attrs(
    _file: &fs::File,
    _attrs: &[(std::ffi::CString, Vec<u8>)],
) -> io::Result<()> {
    Ok(())
}

/// Write `content` atomically to `path` via a unique sibling temp file, `sync_all`,
/// `rename`, and directory `fsync` across the leaf and every newly created ancestor
/// up through the pre-existing parent directory. Preserves existing ownership,
/// permissions, and POSIX/extended access ACLs (stripping any inherited default ACL
/// when replacing a file that had none), and cleans up the staging temp file on any
/// pre-rename error.
fn write_file_atomic_with_dir_sync<F>(
    path: &Path,
    content: &str,
    mut dir_sync: F,
) -> Result<(), ExecuteEffectError>
where
    F: FnMut(&Path) -> io::Result<()>,
{
    let target = resolve_write_target(path).map_err(ExecuteEffectError::BeforeCommit)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    // Track missing ancestors before `create_dir_all` so every newly created directory
    // and the pre-existing owning ancestor are synced for crash durability.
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
        fs::create_dir_all(parent).map_err(ExecuteEffectError::BeforeCommit)?;
    }

    let existing_meta = match fs::metadata(&target) {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(ExecuteEffectError::BeforeCommit(e)),
    };
    let (existing_acl, existing_xattrs) = if existing_meta.is_some() {
        // Verify write access to the existing target without truncating or modifying it,
        // so read-only files (`0444`, denying ACLs, immutable flags) are rejected just like `fs::write`.
        fs::OpenOptions::new()
            .write(true)
            .open(&target)
            .map_err(ExecuteEffectError::BeforeCommit)?;
        let acl = read_access_acl(&target).map_err(ExecuteEffectError::BeforeCommit)?;
        let xattrs = read_extended_attrs(&target).map_err(ExecuteEffectError::BeforeCommit)?;
        (acl, xattrs)
    } else {
        (None, Vec::new())
    };

    let tmp_name = format!(".phoenix-patch-{}.tmp", uuid::Uuid::new_v4());
    let tmp_path = parent.join(tmp_name);
    let mut guard = TempFileGuard::new(tmp_path.clone());

    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if existing_meta.is_some() {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(ExecuteEffectError::BeforeCommit)?;
        if let Some(meta) = existing_meta.as_ref() {
            preserve_ownership(&file, meta).map_err(ExecuteEffectError::BeforeCommit)?;
            apply_extended_attrs(&file, &existing_xattrs)
                .map_err(ExecuteEffectError::BeforeCommit)?;
            if existing_acl.is_none() {
                clear_access_acl(&file).map_err(ExecuteEffectError::BeforeCommit)?;
            }
            file.set_permissions(meta.permissions())
                .map_err(ExecuteEffectError::BeforeCommit)?;
            // Apply ACL after `set_permissions` so `fchmod` does not overwrite the ACL mask.
            if let Some(acl) = existing_acl.as_ref() {
                apply_access_acl(&file, acl).map_err(ExecuteEffectError::BeforeCommit)?;
            }
        }
        file.write_all(content.as_bytes())
            .map_err(ExecuteEffectError::BeforeCommit)?;
        file.sync_all().map_err(ExecuteEffectError::BeforeCommit)?;
    }

    fs::rename(&tmp_path, &target).map_err(ExecuteEffectError::BeforeCommit)?;
    guard.disarm();

    // Post-publication durability sync: failure here means the edit already landed on disk.
    let sync_result = (|| -> io::Result<()> {
        dir_sync(parent)?;
        if let Some((_, intermediate_created)) = missing_ancestors.split_first() {
            for dir in intermediate_created {
                dir_sync(dir)?;
            }
        }
        if let Some(top_created) = missing_ancestors.last() {
            if let Some(existing_parent) = top_created.parent() {
                dir_sync(existing_parent)?;
            }
        }
        Ok(())
    })();
    if let Err(err) = sync_result {
        return Err(ExecuteEffectError::DurabilitySyncFailed(err));
    }
    Ok(())
}

/// Execute patch effects against the real filesystem
pub fn execute_effects(effects: &[PatchEffect]) -> Result<(), ExecuteEffectError> {
    for effect in effects {
        match effect {
            PatchEffect::WriteFile { path, content } => {
                write_file_atomic_with_dir_sync(path, content, sync_dir)?;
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

    #[cfg(unix)]
    #[test]
    fn test_write_follows_multi_hop_dangling_symlink_chain() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let middle = dir.path().join("middle.txt");
        let entry = dir.path().join("entry.txt");
        std::os::unix::fs::symlink(&target, &middle).unwrap();
        std::os::unix::fs::symlink(&middle, &entry).unwrap();

        execute_effects(&[PatchEffect::WriteFile {
            path: entry.clone(),
            content: "created through chain".to_string(),
        }])
        .unwrap();

        assert!(fs::symlink_metadata(&entry)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(fs::symlink_metadata(&middle)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "created through chain"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_write_rejects_symlink_cycle() {
        let dir = tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();

        let err = execute_effects(&[PatchEffect::WriteFile {
            path: a,
            content: "loop".to_string(),
        }])
        .unwrap_err();
        assert!(matches!(err, ExecuteEffectError::BeforeCommit(_)));
    }

    #[test]
    fn test_write_syncs_every_newly_created_ancestor_directory() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("a/b/c/file.txt");
        let mut synced = Vec::new();

        write_file_atomic_with_dir_sync(&path, "nested", |d| {
            synced.push(d.to_path_buf());
            Ok(())
        })
        .unwrap();

        assert_eq!(
            synced,
            vec![
                dir.path().join("a/b/c"),
                dir.path().join("a/b"),
                dir.path().join("a"),
                dir.path().to_path_buf(),
            ]
        );
    }

    #[test]
    fn test_post_rename_sync_failure_reports_durability_sync_failed() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("committed.txt");
        fs::write(&path, "before").unwrap();

        let err = write_file_atomic_with_dir_sync(&path, "after", |_| {
            Err(io::Error::other("injected dir fsync EIO"))
        })
        .unwrap_err();

        assert!(matches!(err, ExecuteEffectError::DurabilitySyncFailed(_)));
        assert_eq!(fs::read_to_string(&path).unwrap(), "after");
    }

    #[cfg(unix)]
    #[test]
    fn test_write_rejects_readonly_existing_file() {
        use std::os::unix::fs::PermissionsExt as _;

        // Root bypasses DAC mode bits on Unix; only assert when unprivileged.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }

        let dir = tempdir().unwrap();
        let path = dir.path().join("readonly.txt");
        fs::write(&path, "immutable content").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();

        let err = execute_effects(&[PatchEffect::WriteFile {
            path: path.clone(),
            content: "overwritten".to_string(),
        }])
        .unwrap_err();

        match err {
            ExecuteEffectError::BeforeCommit(io_err) => {
                assert_eq!(io_err.kind(), io::ErrorKind::PermissionDenied);
            }
            ExecuteEffectError::DurabilitySyncFailed(io_err) => {
                panic!(
                    "expected BeforeCommit(PermissionDenied), got DurabilitySyncFailed({io_err})"
                );
            }
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "immutable content");
        // Restore write permission so TempDir cleans up smoothly
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn test_write_preserves_extended_attributes() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;

        let dir = tempdir().unwrap();
        let path = dir.path().join("xattr.txt");
        fs::write(&path, "before").unwrap();

        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let attr_name = c"user.review-metadata";
        let attr_val = b"approved-v1";
        #[cfg(target_os = "linux")]
        let rc = unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                attr_name.as_ptr(),
                attr_val.as_ptr().cast(),
                attr_val.len(),
                0,
            )
        };
        #[cfg(target_os = "macos")]
        let rc = unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                attr_name.as_ptr(),
                attr_val.as_ptr().cast(),
                attr_val.len(),
                0,
                0,
            )
        };
        if rc != 0 {
            // Skip only if the test filesystem does not support user xattrs.
            return;
        }

        execute_effects(&[PatchEffect::WriteFile {
            path: path.clone(),
            content: "after".to_string(),
        }])
        .unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "after");
        let after_attrs = read_extended_attrs(&path).unwrap();
        let found = after_attrs
            .iter()
            .find(|(k, _)| k.as_c_str() == attr_name)
            .map(|(_, v)| v.as_slice());
        assert_eq!(
            found,
            Some(attr_val.as_slice()),
            "user.review-metadata xattr must survive atomic replacement"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_write_preserves_macos_acl() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("acl.txt");
        fs::write(&path, "before").unwrap();

        let status = std::process::Command::new("chmod")
            .args(["+a", "nobody deny read"])
            .arg(&path)
            .status()
            .expect("chmod +a");
        if !status.success() {
            return;
        }
        assert!(read_access_acl(&path).unwrap().is_some());

        execute_effects(&[PatchEffect::WriteFile {
            path: path.clone(),
            content: "after".to_string(),
        }])
        .unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "after");
        assert!(
            read_access_acl(&path).unwrap().is_some(),
            "macOS ACL must be preserved across atomic patch replacement"
        );
        let listing = std::process::Command::new("ls")
            .args(["-le"])
            .arg(&path)
            .output()
            .expect("ls -le");
        assert!(
            String::from_utf8_lossy(&listing.stdout).contains("user:nobody deny read"),
            "expected preserved ACL entry in ls -le output: {}",
            String::from_utf8_lossy(&listing.stdout)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_write_preserves_linux_posix_acl() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::PermissionsExt as _;

        #[repr(C)]
        struct PosixAclEntry {
            tag: u16,
            perm: u16,
            id: u32,
        }
        #[repr(C)]
        struct PosixAcl5 {
            version: u32,
            entries: [PosixAclEntry; 5],
        }

        let dir = tempdir().unwrap();
        let path = dir.path().join("acl.txt");
        fs::write(&path, "before").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        // Build a minimal POSIX access ACL (version 2) that denies owning group (0)
        // while granting read (4) to a named uid (65534) with mask = 4 -> mode 0640.
        let acl = PosixAcl5 {
            version: 2,
            entries: [
                PosixAclEntry {
                    tag: 0x01,
                    perm: 6,
                    id: u32::MAX,
                }, // ACL_USER_OBJ rw-
                PosixAclEntry {
                    tag: 0x02,
                    perm: 4,
                    id: 65534,
                }, // ACL_USER r--
                PosixAclEntry {
                    tag: 0x04,
                    perm: 0,
                    id: u32::MAX,
                }, // ACL_GROUP_OBJ ---
                PosixAclEntry {
                    tag: 0x10,
                    perm: 4,
                    id: u32::MAX,
                }, // ACL_MASK r--
                PosixAclEntry {
                    tag: 0x20,
                    perm: 0,
                    id: u32::MAX,
                }, // ACL_OTHER ---
            ],
        };
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let rc = unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                c"system.posix_acl_access".as_ptr(),
                (&raw const acl).cast(),
                std::mem::size_of::<PosixAcl5>(),
                0,
            )
        };
        if rc != 0 {
            // Filesystem (e.g. tmpfs without CONFIG_TMPFS_POSIX_ACL) may not support POSIX ACLs.
            return;
        }
        let before_acl = read_access_acl(&path).unwrap().expect("ACL just set");

        execute_effects(&[PatchEffect::WriteFile {
            path: path.clone(),
            content: "after".to_string(),
        }])
        .unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "after");
        let after_acl = read_access_acl(&path)
            .unwrap()
            .expect("POSIX access ACL must be preserved across atomic replacement");
        assert_eq!(after_acl.0, before_acl.0);
    }
}
