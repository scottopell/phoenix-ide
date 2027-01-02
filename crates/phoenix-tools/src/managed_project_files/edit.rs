use super::{leaf, open_at, pinned_root, MAX_FILE_BYTES};
use std::ffi::CString;
use std::fs::File;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io::Read;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[derive(Debug)]
pub enum EditOutcome {
    Refused(io::Error),
    Exchanged { conflict: bool },
    Uncertain(io::Error),
}

#[cfg(target_os = "macos")]
fn reject_extended_acl(file: &File) -> io::Result<()> {
    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut libc::c_void;
        fn acl_get_entry(
            acl: *mut libc::c_void,
            entry_id: libc::c_int,
            entry: *mut *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_free(object: *mut libc::c_void) -> libc::c_int;
    }
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), 0x100) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(error);
    }
    let mut entry = std::ptr::null_mut();
    let result = unsafe { acl_get_entry(acl, 0, &mut entry) };
    let error = io::Error::last_os_error();
    unsafe {
        acl_free(acl);
    }
    match result {
        0 => Err(io::Error::other("extended ACL prevents private custody")),
        _ => Err(error),
    }
}

#[cfg(target_os = "macos")]
fn reject_file_extended_attributes(file: &File) -> io::Result<()> {
    let length = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0, 0) };
    if length < 0 {
        return Err(io::Error::last_os_error());
    }
    if length == 0 {
        return Ok(());
    }
    let size = usize::try_from(length).map_err(|_| io::Error::other("invalid xattr list size"))?;
    if size > 65_536 {
        return Err(io::Error::other("xattr list exceeds supported size"));
    }
    let mut names = vec![0_u8; size];
    let read =
        unsafe { libc::flistxattr(file.as_raw_fd(), names.as_mut_ptr().cast(), names.len(), 0) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    if usize::try_from(read).ok() != Some(size) {
        return Err(io::Error::other("xattr enumeration changed or is invalid"));
    }
    validate_darwin_xattr_names(&names)
}

#[cfg(target_os = "macos")]
fn validate_darwin_xattr_names(names: &[u8]) -> io::Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    if names.last() != Some(&0) {
        return Err(io::Error::other("xattr enumeration changed or is invalid"));
    }
    // Darwin's OS-managed provenance is bookkeeping, not copied user metadata.
    if names[..names.len() - 1]
        .split(|byte| *byte == 0)
        .any(|name| name != b"com.apple.provenance")
    {
        return Err(io::Error::other(
            "extended attributes are unsupported for private custody",
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn reject_extended_acl(file: &File) -> io::Result<()> {
    let length = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0) };
    if length < 0 {
        return Err(io::Error::last_os_error());
    }
    if length != 0 {
        return Err(io::Error::other(
            "extended attributes are unsupported for private custody",
        ));
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn reject_extended_acl(_file: &File) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "private custody is unavailable",
    ))
}

fn private_directory(
    workspace: &Path,
    workspace_identity: &str,
    expected_device: u64,
) -> io::Result<File> {
    let directory = pinned_root(workspace, workspace_identity)?;
    let metadata = directory.metadata()?;
    if metadata.dev() != expected_device
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o7777 != 0o700
    {
        return Err(io::Error::other(
            "custody directory is not private and owned",
        ));
    }
    reject_extended_acl(&directory)?;
    Ok(directory)
}

#[cfg(target_os = "linux")]
fn exchange(
    source: &File,
    source_name: &CString,
    target: &File,
    target_name: &CString,
) -> io::Result<()> {
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            source.as_raw_fd(),
            source_name.as_ptr(),
            target.as_raw_fd(),
            target_name.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "macos")]
fn exchange(
    source: &File,
    source_name: &CString,
    target: &File,
    target_name: &CString,
) -> io::Result<()> {
    let result = unsafe {
        libc::renameatx_np(
            source.as_raw_fd(),
            source_name.as_ptr(),
            target.as_raw_fd(),
            target_name.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn exchange(_: &File, _: &CString, _: &File, _: &CString) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic exchange is unavailable",
    ))
}

fn validate_edit_permissions(uid: u32, mode: u32, owner: u32) -> io::Result<()> {
    if uid != owner || mode & 0o200 == 0 || mode & 0o7000 != 0 {
        return Err(io::Error::other(
            "managed file ownership or mode is unsupported",
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn observe(dir: &File, name: &CString) -> io::Result<(std::fs::Metadata, Vec<u8>)> {
    observe_with_hook(dir, name, || {})
}

#[cfg(target_os = "linux")]
fn observe_with_hook(
    dir: &File,
    name: &CString,
    after_pin: impl FnOnce(),
) -> io::Result<(std::fs::Metadata, Vec<u8>)> {
    let pinned = open_at(dir, name, libc::O_PATH, 0)?;
    let metadata = pinned.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(io::Error::other("unsupported managed file"));
    }
    validate_edit_permissions(metadata.uid(), metadata.mode(), unsafe { libc::geteuid() })?;
    after_pin();
    let file = File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?;
    let opened = file.metadata()?;
    if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() || !opened.is_file() {
        return Err(io::Error::other("pinned managed file changed"));
    }
    validate_edit_permissions(opened.uid(), opened.mode(), unsafe { libc::geteuid() })?;
    reject_extended_acl(&file)?;
    let mut bytes = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(io::Error::other("managed file too large"));
    }
    Ok((metadata, bytes))
}

#[cfg(target_os = "macos")]
struct ObservationPin<'a> {
    directory: &'a File,
    name: CString,
    device: libc::dev_t,
    inode: libc::ino_t,
    removed: bool,
}

#[cfg(target_os = "macos")]
impl ObservationPin<'_> {
    fn remove(&mut self) -> io::Result<()> {
        if self.removed {
            return Ok(());
        }
        let stat = stat_at(self.directory, &self.name)?;
        if stat.st_dev != self.device || stat.st_ino != self.inode {
            return Err(io::Error::other("observation pin binding changed"));
        }
        if unsafe { libc::unlinkat(self.directory.as_raw_fd(), self.name.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        self.removed = true;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
impl Drop for ObservationPin<'_> {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

#[cfg(target_os = "macos")]
fn stat_at(dir: &File, name: &CString) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let result = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { stat.assume_init() })
}

#[cfg(target_os = "macos")]
fn observe_with_pin(
    dir: &File,
    name: &CString,
    custody: &File,
    pin_name: &CString,
    may_remain: &std::cell::Cell<bool>,
    before_pin: impl FnOnce(),
    after_pin: impl FnOnce(),
) -> io::Result<(std::fs::Metadata, Vec<u8>)> {
    let before = stat_at(dir, name)?;
    if before.st_mode & libc::S_IFMT != libc::S_IFREG
        || before.st_nlink != 1
        || before.st_size > MAX_FILE_BYTES as i64
    {
        return Err(io::Error::other("unsupported managed file"));
    }
    validate_edit_permissions(before.st_uid, u32::from(before.st_mode), unsafe {
        libc::geteuid()
    })?;
    before_pin();
    if unsafe {
        libc::linkat(
            dir.as_raw_fd(),
            name.as_ptr(),
            custody.as_raw_fd(),
            pin_name.as_ptr(),
            0,
        )
    } != 0
    {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::AlreadyExists {
            may_remain.set(true);
        }
        return Err(error);
    }
    may_remain.set(true);
    let pinned = stat_at(custody, pin_name)?;
    let mut pin = ObservationPin {
        directory: custody,
        name: pin_name.clone(),
        device: pinned.st_dev,
        inode: pinned.st_ino,
        removed: false,
    };
    let observation = (|| -> io::Result<(std::fs::Metadata, Vec<u8>)> {
        after_pin();
        let current = stat_at(dir, name)?;
        if pinned.st_mode & libc::S_IFMT != libc::S_IFREG
            || pinned.st_nlink != 2
            || pinned.st_dev != before.st_dev
            || pinned.st_ino != before.st_ino
            || current.st_dev != pinned.st_dev
            || current.st_ino != pinned.st_ino
        {
            return Err(io::Error::other("pinned managed file changed"));
        }
        let file = open_at(custody, pin_name, libc::O_RDONLY | libc::O_NONBLOCK, 0)?;
        let metadata = file.metadata()?;
        if metadata.dev() != pinned.st_dev as u64
            || metadata.ino() != pinned.st_ino as u64
            || !metadata.is_file()
        {
            return Err(io::Error::other("pinned managed file changed"));
        }
        validate_edit_permissions(metadata.uid(), metadata.mode(), unsafe { libc::geteuid() })?;
        reject_extended_acl(&file)?;
        reject_file_extended_attributes(&file)?;
        let mut bytes = Vec::new();
        file.take((MAX_FILE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(io::Error::other("managed file too large"));
        }
        Ok((metadata, bytes))
    })();
    pin.remove()?;
    may_remain.set(false);
    let (metadata, bytes) = observation?;
    let current = stat_at(dir, name)?;
    if current.st_dev != pinned.st_dev || current.st_ino != pinned.st_ino || current.st_nlink != 1 {
        return Err(io::Error::other("observed entry binding changed"));
    }
    Ok((metadata, bytes))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn observe(_dir: &File, _name: &CString) -> io::Result<(std::fs::Metadata, Vec<u8>)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "safe managed edit inspection is unavailable on this platform",
    ))
}

/// Git visibility rules for the identity-pinned edit custody directory.
#[derive(Clone, Copy)]
pub enum CustodyLayout {
    Workspace,
    CheckoutSibling,
}

fn verify_git_visibility(layout: CustodyLayout, path: &Path, dir: &File) -> io::Result<()> {
    if matches!(layout, CustodyLayout::Workspace) {
        return Ok(());
    }
    let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            c".git".as_ptr(),
            metadata.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } == 0
    {
        return Err(io::Error::other("checkout custody contains a Git marker"));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::ENOENT) {
        return Err(error);
    }
    for ancestor in path.ancestors().skip(1) {
        match std::fs::symlink_metadata(ancestor.join(".git")) {
            Ok(_) => {
                return Err(io::Error::other(
                    "checkout custody ancestor contains a Git marker",
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Exchanges a staged edit while retaining the displaced entry in the identity-pinned workspace.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn exchange_retaining_displaced(
    workspace: &Path,
    root: &Path,
    identity: &str,
    workspace_identity: &str,
    layout: CustodyLayout,
    token: &str,
    name: &str,
    expected: &[u8],
    replacement: &[u8],
) -> EditOutcome {
    exchange_retaining_displaced_with_hook(
        workspace,
        root,
        identity,
        workspace_identity,
        layout,
        token,
        name,
        expected,
        replacement,
        |_| {},
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn exchange_retaining_displaced_with_hook(
    workspace: &Path,
    root: &Path,
    identity: &str,
    workspace_identity: &str,
    layout: CustodyLayout,
    token: &str,
    name: &str,
    expected: &[u8],
    replacement: &[u8],
    mut exchange_hook: impl FnMut(bool),
) -> EditOutcome {
    let may_remain = std::cell::Cell::new(false);
    let prepare = || -> io::Result<(File, File, CString, CString, std::fs::Metadata)> {
        if expected.len() > MAX_FILE_BYTES
            || replacement.len() > MAX_FILE_BYTES
            || token.len() != 32
            || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(io::Error::other("invalid edit input"));
        }
        let target_name = leaf(name)?;
        let root_dir = pinned_root(root, identity)?;
        let custody = private_directory(workspace, workspace_identity, root_dir.metadata()?.dev())?;
        verify_git_visibility(layout, workspace, &custody)?;
        #[cfg(target_os = "linux")]
        let (metadata, before) = observe(&root_dir, &target_name)?;
        #[cfg(target_os = "macos")]
        let (metadata, before) = observe_with_pin(
            &root_dir,
            &target_name,
            &custody,
            &CString::new(format!(".phoenix-observe-{token}-target")).unwrap(),
            &may_remain,
            || {},
            || {},
        )?;
        if before != expected {
            return Err(io::Error::other("stale managed edit"));
        }
        verify_git_visibility(layout, workspace, &custody)?;
        let staged_name = CString::new(format!(".phoenix-edit-{token}")).unwrap();
        let mut staged = open_at(
            &custody,
            &staged_name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )
        .inspect_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                may_remain.set(true);
            }
        })?;
        may_remain.set(true);
        #[cfg(target_os = "macos")]
        let mode = libc::mode_t::try_from(metadata.mode() & 0o700)
            .map_err(|_| io::Error::other("invalid staged file mode"))?;
        #[cfg(not(target_os = "macos"))]
        let mode = metadata.mode() & 0o700;
        if unsafe { libc::fchmod(staged.as_raw_fd(), mode) } != 0 {
            return Err(io::Error::last_os_error());
        }
        reject_extended_acl(&staged)?;
        staged.write_all(replacement)?;
        staged.sync_all()?;
        custody.sync_all()?;
        Ok((root_dir, custody, target_name, staged_name, metadata))
    };
    let (root_dir, custody, target_name, staged_name, expected_identity) = match prepare() {
        Ok(value) => value,
        Err(error) => {
            return if may_remain.get() {
                EditOutcome::Uncertain(error)
            } else {
                EditOutcome::Refused(error)
            }
        }
    };
    let verify_bindings = || -> io::Result<()> {
        pinned_root(root, identity)?;
        let current = private_directory(workspace, workspace_identity, root_dir.metadata()?.dev())?;
        verify_git_visibility(layout, workspace, &current)
    };
    exchange_hook(false);
    if let Err(error) = verify_bindings() {
        return EditOutcome::Uncertain(error);
    }
    if let Err(error) = exchange(&custody, &staged_name, &root_dir, &target_name) {
        return EditOutcome::Uncertain(error);
    }
    exchange_hook(true);
    if let Err(error) = custody.sync_all().and_then(|()| root_dir.sync_all()) {
        return EditOutcome::Uncertain(error);
    }
    if let Err(error) = verify_bindings() {
        return EditOutcome::Uncertain(error);
    }
    #[cfg(target_os = "linux")]
    let displaced = observe(&custody, &staged_name);
    #[cfg(target_os = "macos")]
    let displaced = observe_with_pin(
        &custody,
        &staged_name,
        &custody,
        &CString::new(format!(".phoenix-observe-{token}-displaced")).unwrap(),
        &may_remain,
        || {},
        || {},
    );
    let (actual, bytes) = match displaced {
        Ok(observation) => observation,
        Err(error) => return EditOutcome::Uncertain(error),
    };
    if actual.dev() != expected_identity.dev() || actual.ino() != expected_identity.ino() {
        return EditOutcome::Uncertain(io::Error::other("displaced entry identity is unverified"));
    }
    #[cfg(target_os = "linux")]
    {
        let current = match open_at(&custody, &staged_name, libc::O_PATH, 0)
            .and_then(|file| file.metadata())
        {
            Ok(metadata) => metadata,
            Err(error) => return EditOutcome::Uncertain(error),
        };
        if current.dev() != actual.dev() || current.ino() != actual.ino() {
            return EditOutcome::Uncertain(io::Error::other("recovery entry binding changed"));
        }
    }
    let conflict = bytes != expected || actual.mode() & 0o700 != expected_identity.mode() & 0o700;
    if let Err(error) = verify_bindings() {
        return EditOutcome::Uncertain(error);
    }
    EditOutcome::Exchanged { conflict }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, String) {
        let workspace = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        std::fs::set_permissions(workspace.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(workspace.path().metadata().unwrap().mode() & 0o7777, 0o700);
        let root = workspace.path().join("checkout");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("target"), b"old").unwrap();
        let metadata = root.metadata().unwrap();
        let identity = format!("{}:{}", metadata.dev(), metadata.ino());
        (workspace, root, identity)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn observation_pins_regular_file_before_path_substitution() {
        let (workspace, root, identity) = fixture();
        let dir = pinned_root(&root, &identity).unwrap();
        let name = leaf("target").unwrap();
        let fifo = CString::new(root.join("fifo").as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let (_, bytes) = observe_with_hook(&dir, &name, || {
            std::fs::rename(root.join("target"), workspace.path().join("old")).unwrap();
            std::fs::rename(root.join("fifo"), root.join("target")).unwrap();
        })
        .unwrap();
        assert_eq!(bytes, b"old");
        assert!(observe(&dir, &name).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn observation_pin_rejects_fifo_substitution_and_cleans_up() {
        let (workspace, root, _) = fixture();
        let custody = File::open(workspace.path()).unwrap();
        let dir = pinned_root(
            &root,
            &format!(
                "{}:{}",
                root.metadata().unwrap().dev(),
                root.metadata().unwrap().ino()
            ),
        )
        .unwrap();
        let target = leaf("target").unwrap();
        let pin = CString::new(".phoenix-observe-test-target").unwrap();
        let fifo = CString::new(root.join("fifo").as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let result = observe_with_pin(
            &dir,
            &target,
            &custody,
            &pin,
            &std::cell::Cell::new(false),
            || {},
            || {
                std::fs::rename(root.join("target"), workspace.path().join("saved")).unwrap();
                std::fs::rename(root.join("fifo"), root.join("target")).unwrap();
            },
        );
        assert!(result.is_err());
        assert!(!workspace
            .path()
            .join(".phoenix-observe-test-target")
            .exists());
        assert_eq!(
            std::fs::read(workspace.path().join("saved")).unwrap(),
            b"old"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn observation_pin_cleanup_failure_reports_possible_residue() {
        let (workspace, root, identity) = fixture();
        let custody = File::open(workspace.path()).unwrap();
        let dir = pinned_root(&root, &identity).unwrap();
        let pin = CString::new(".phoenix-observe-test-target").unwrap();
        let may_remain = std::cell::Cell::new(false);
        let result = observe_with_pin(
            &dir,
            &leaf("target").unwrap(),
            &custody,
            &pin,
            &may_remain,
            || {},
            || {
                std::fs::rename(
                    workspace.path().join(".phoenix-observe-test-target"),
                    workspace.path().join("saved-pin"),
                )
                .unwrap()
            },
        );
        assert!(result.is_err());
        assert!(may_remain.get());
        assert_eq!(
            std::fs::read(workspace.path().join("saved-pin")).unwrap(),
            b"old"
        );
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"old");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn observation_rejects_special_entry_substituted_before_pin() {
        for symlink in [false, true] {
            let (workspace, root, identity) = fixture();
            let custody = File::open(workspace.path()).unwrap();
            let dir = pinned_root(&root, &identity).unwrap();
            let target = leaf("target").unwrap();
            let pin = CString::new(".phoenix-observe-test").unwrap();
            let crossing = root.join("crossing");
            if symlink {
                std::os::unix::fs::symlink("target", &crossing).unwrap();
            } else {
                let fifo = CString::new(crossing.as_os_str().as_encoded_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
            }
            let result = observe_with_pin(
                &dir,
                &target,
                &custody,
                &pin,
                &std::cell::Cell::new(false),
                || {
                    std::fs::rename(root.join("target"), workspace.path().join("saved")).unwrap();
                    std::fs::rename(&crossing, root.join("target")).unwrap();
                },
                || {},
            );
            assert!(result.is_err());
            assert!(
                std::fs::symlink_metadata(workspace.path().join(".phoenix-observe-test")).is_err()
            );
            assert_eq!(
                std::fs::read(workspace.path().join("saved")).unwrap(),
                b"old"
            );
        }
    }

    #[test]
    fn crossing_fifo_is_retained_with_uncertain_identity() {
        use std::os::unix::fs::FileTypeExt;
        let (workspace, root, identity) = fixture();
        let metadata = workspace.path().metadata().unwrap();
        let workspace_identity = format!("{}:{}", metadata.dev(), metadata.ino());
        let fifo = CString::new(root.join("fifo").as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let outcome = exchange_retaining_displaced_with_hook(
            workspace.path(),
            &root,
            &identity,
            &workspace_identity,
            CustodyLayout::Workspace,
            "11111111111111111111111111111111",
            "target",
            b"old",
            b"new",
            |after| {
                if !after {
                    std::fs::rename(root.join("fifo"), root.join("target")).unwrap();
                }
            },
        );
        assert!(matches!(outcome, EditOutcome::Uncertain(_)));
        assert!(std::fs::symlink_metadata(
            workspace
                .path()
                .join(".phoenix-edit-11111111111111111111111111111111")
        )
        .unwrap()
        .file_type()
        .is_fifo());
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"new");
    }

    #[test]
    fn missing_or_replaced_retained_leaf_is_uncertain() {
        for replace in [false, true] {
            let (workspace, root, identity) = fixture();
            let metadata = workspace.path().metadata().unwrap();
            let workspace_identity = format!("{}:{}", metadata.dev(), metadata.ino());
            let retained = workspace
                .path()
                .join(".phoenix-edit-22222222222222222222222222222222");
            let saved = workspace.path().join("displaced-saved");
            let outcome = exchange_retaining_displaced_with_hook(
                workspace.path(),
                &root,
                &identity,
                &workspace_identity,
                CustodyLayout::Workspace,
                "22222222222222222222222222222222",
                "target",
                b"old",
                b"new",
                |after| {
                    if after {
                        std::fs::rename(&retained, &saved).unwrap();
                        if replace {
                            std::fs::write(&retained, b"replacement").unwrap();
                        }
                    }
                },
            );
            assert!(matches!(outcome, EditOutcome::Uncertain(_)));
            assert_eq!(std::fs::read(&saved).unwrap(), b"old");
            assert_eq!(std::fs::read(root.join("target")).unwrap(), b"new");
            if replace {
                assert_eq!(std::fs::read(&retained).unwrap(), b"replacement");
            }
        }
    }

    #[test]
    fn stale_before_exchange_refuses_without_touching_target() {
        let (workspace, root, identity) = fixture();
        let outcome = exchange_retaining_displaced(
            workspace.path(),
            &root,
            &identity,
            &format!(
                "{}:{}",
                workspace.path().metadata().unwrap().dev(),
                workspace.path().metadata().unwrap().ino()
            ),
            CustodyLayout::Workspace,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "target",
            b"stale",
            b"new",
        );
        assert!(
            matches!(outcome, EditOutcome::Refused(error) if error.to_string() == "stale managed edit")
        );
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"old");
    }

    #[test]
    fn read_only_target_is_refused_without_staging() {
        let (workspace, root, identity) = fixture();
        let target = root.join("target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).unwrap();
        let metadata = workspace.path().metadata().unwrap();
        let workspace_identity = format!("{}:{}", metadata.dev(), metadata.ino());
        let outcome = exchange_retaining_displaced(
            workspace.path(),
            &root,
            &identity,
            &workspace_identity,
            CustodyLayout::Workspace,
            "33333333333333333333333333333333",
            "target",
            b"old",
            b"new",
        );
        assert!(
            matches!(outcome, EditOutcome::Refused(error) if error.to_string() == "managed file ownership or mode is unsupported")
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(target.metadata().unwrap().mode() & 0o7777, 0o444);
        assert_eq!(std::fs::read_dir(workspace.path()).unwrap().count(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_xattr_names_allow_only_provenance() {
        assert!(validate_darwin_xattr_names(b"").is_ok());
        assert!(validate_darwin_xattr_names(b"com.apple.provenance\0").is_ok());
        assert!(
            validate_darwin_xattr_names(b"com.apple.provenance\0com.apple.quarantine\0").is_err()
        );
        assert!(validate_darwin_xattr_names(b"com.apple.ResourceFork\0").is_err());
        assert!(validate_darwin_xattr_names(b"com.apple.provenance").is_err());
        assert!(validate_darwin_xattr_names(b"\0").is_err());
    }

    #[test]
    fn extended_attributes_are_refused_without_staging() {
        let (workspace, root, identity) = fixture();
        let target = root.join("target");
        let file = File::open(&target).unwrap();
        let original_mode = file.metadata().unwrap().mode() & 0o7777;
        let name = CString::new("user.phoenix-test").unwrap();
        let value = b"metadata";
        #[cfg(target_os = "linux")]
        let result = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        assert_eq!(result, 0);
        let metadata = workspace.path().metadata().unwrap();
        let workspace_identity = format!("{}:{}", metadata.dev(), metadata.ino());
        let outcome = exchange_retaining_displaced(
            workspace.path(),
            &root,
            &identity,
            &workspace_identity,
            CustodyLayout::Workspace,
            "55555555555555555555555555555555",
            "target",
            b"old",
            b"new",
        );
        assert!(matches!(outcome, EditOutcome::Refused(error)
            if error.to_string() == "extended attributes are unsupported for private custody"));
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        let after = target.metadata().unwrap();
        assert_eq!(after.mode() & 0o7777, original_mode);
        assert_eq!(
            (after.dev(), after.ino()),
            (
                file.metadata().unwrap().dev(),
                file.metadata().unwrap().ino()
            )
        );
        let mut retained = [0_u8; 32];
        #[cfg(target_os = "linux")]
        let length = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                retained.as_mut_ptr().cast(),
                retained.len(),
            )
        };
        #[cfg(target_os = "macos")]
        let length = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                retained.as_mut_ptr().cast(),
                retained.len(),
                0,
                0,
            )
        };
        assert_eq!(usize::try_from(length).unwrap(), value.len());
        assert_eq!(&retained[..value.len()], value);
        assert_eq!(std::fs::read_dir(workspace.path()).unwrap().count(), 1);
    }

    #[test]
    fn foreign_owner_and_special_modes_are_unsupported() {
        assert!(validate_edit_permissions(42, 0o644, 43).is_err());
        assert!(validate_edit_permissions(42, 0o4644, 42).is_err());
        assert!(validate_edit_permissions(42, 0o644, 42).is_ok());
    }

    #[test]
    fn tightens_normal_git_file_modes_to_owner_only() {
        for mode in [0o644, 0o755] {
            let (workspace, root, identity) = fixture();
            let target = root.join("target");
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode)).unwrap();
            let metadata = workspace.path().metadata().unwrap();
            let workspace_identity = format!("{}:{}", metadata.dev(), metadata.ino());
            let outcome = exchange_retaining_displaced(
                workspace.path(),
                &root,
                &identity,
                &workspace_identity,
                CustodyLayout::Workspace,
                "44444444444444444444444444444444",
                "target",
                b"old",
                b"new",
            );
            assert!(matches!(
                outcome,
                EditOutcome::Exchanged { conflict: false }
            ));
            assert_eq!(std::fs::read(&target).unwrap(), b"new");
            assert_eq!(target.metadata().unwrap().mode() & 0o7777, mode & 0o700);
        }
    }

    #[test]
    fn custody_directory_with_group_access_is_refused() {
        let (workspace, root, identity) = fixture();
        std::fs::set_permissions(workspace.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
        let metadata = workspace.path().metadata().unwrap();
        let workspace_identity = format!("{}:{}", metadata.dev(), metadata.ino());
        let outcome = exchange_retaining_displaced(
            workspace.path(),
            &root,
            &identity,
            &workspace_identity,
            CustodyLayout::Workspace,
            "dddddddddddddddddddddddddddddddd",
            "target",
            b"old",
            b"new",
        );
        assert!(
            matches!(outcome, EditOutcome::Refused(error) if error.to_string() == "custody directory is not private and owned")
        );
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"old");
    }

    #[test]
    fn crossing_replacement_preserves_displaced_and_proposal() {
        let (workspace, root, identity) = fixture();
        let outcome = exchange_retaining_displaced_with_hook(
            workspace.path(),
            &root,
            &identity,
            &format!(
                "{}:{}",
                workspace.path().metadata().unwrap().dev(),
                workspace.path().metadata().unwrap().ino()
            ),
            CustodyLayout::Workspace,
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "target",
            b"old",
            b"new",
            |after| {
                if !after {
                    std::fs::write(root.join("external"), b"external").unwrap();
                    std::fs::rename(root.join("external"), root.join("target")).unwrap();
                }
            },
        );
        assert!(matches!(outcome, EditOutcome::Uncertain(_)));
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(
                workspace
                    .path()
                    .join(".phoenix-edit-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
            )
            .unwrap(),
            b"external"
        );
    }

    #[test]
    fn checkout_sibling_git_marker_during_exchange_retains_evidence() {
        for ancestor in [false, true] {
            for after_exchange in [false, true] {
                let (parent, root, identity) = fixture();
                let parent_path = parent.path().canonicalize().unwrap();
                let root = root.canonicalize().unwrap();
                let custody = parent_path.join("checkout-custody");
                std::fs::create_dir(&custody).unwrap();
                std::fs::set_permissions(&custody, std::fs::Permissions::from_mode(0o700)).unwrap();
                let metadata = custody.metadata().unwrap();
                let custody_identity = format!("{}:{}", metadata.dev(), metadata.ino());
                let marker = if ancestor { &parent_path } else { &custody }.join(".git");
                let token = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
                let outcome = exchange_retaining_displaced_with_hook(
                    &custody,
                    &root,
                    &identity,
                    &custody_identity,
                    CustodyLayout::CheckoutSibling,
                    token,
                    "target",
                    b"old",
                    b"new",
                    |after| {
                        if after == after_exchange {
                            std::fs::write(&marker, b"gitdir: ../not-a-repository\n").unwrap();
                        }
                    },
                );
                assert!(
                    matches!(outcome, EditOutcome::Uncertain(error) if error.to_string().contains("contains a Git marker"))
                );
                let evidence =
                    std::fs::read(custody.join(format!(".phoenix-edit-{token}"))).unwrap();
                let target = std::fs::read(root.join("target")).unwrap();
                if after_exchange {
                    assert_eq!(evidence, b"old");
                    assert_eq!(target, b"new");
                } else {
                    assert_eq!(evidence, b"new");
                    assert_eq!(target, b"old");
                }
                assert_eq!(
                    std::fs::read(&marker).unwrap(),
                    b"gitdir: ../not-a-repository\n"
                );
                assert_eq!(
                    std::fs::read_dir(&custody)
                        .unwrap()
                        .filter_map(Result::ok)
                        .filter(|entry| entry
                            .file_name()
                            .as_encoded_bytes()
                            .starts_with(b".phoenix-observe-"))
                        .count(),
                    0
                );
            }
        }
    }

    #[test]
    fn checkout_root_git_index_excludes_retained_sibling_evidence() {
        let (parent, root, identity) = fixture();
        let custody = parent.path().join("checkout-custody");
        std::fs::create_dir(&custody).unwrap();
        std::fs::set_permissions(&custody, std::fs::Permissions::from_mode(0o700)).unwrap();
        let meta = custody.metadata().unwrap();
        let custody_identity = format!("{}:{}", meta.dev(), meta.ino());
        let git = |args: &[&str]| {
            let output = phoenix_core::git::isolated_command(&[])
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{:?}: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        git(&["init", "-q", "--template=/dev/null"]);
        git(&["add", "-A"]);
        let token = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let outcome = exchange_retaining_displaced_with_hook(
            &custody,
            &root,
            &identity,
            &custody_identity,
            CustodyLayout::CheckoutSibling,
            token,
            "target",
            b"old",
            b"new",
            |after| {
                if !after {
                    std::fs::write(root.join("external"), b"displaced bytes").unwrap();
                    std::fs::rename(root.join("external"), root.join("target")).unwrap();
                }
            },
        );
        assert!(matches!(outcome, EditOutcome::Uncertain(_)));
        assert_eq!(
            std::fs::read(custody.join(format!(".phoenix-edit-{token}"))).unwrap(),
            b"displaced bytes"
        );
        #[cfg(target_os = "macos")]
        {
            let name = ".phoenix-observe-retained-target";
            let retained = custody.join(".phoenix-observe-retained-evidence");
            let may_remain = std::cell::Cell::new(false);
            let result = observe_with_pin(
                &pinned_root(&root, &identity).unwrap(),
                &leaf("target").unwrap(),
                &File::open(&custody).unwrap(),
                &CString::new(name).unwrap(),
                &may_remain,
                || {},
                || std::fs::rename(custody.join(name), &retained).unwrap(),
            );
            assert!(result.is_err());
            assert!(may_remain.get());
            assert_eq!(std::fs::read(retained).unwrap(), b"new");
        }
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"new");
        assert!(git(&["ls-files", "--others", "-z"]).is_empty());
        git(&["add", "-A"]);
        assert_eq!(git(&["ls-files", "-z"]), b"target\0");
    }

    #[test]
    fn crossing_symlink_is_retained_without_following_it() {
        use std::os::unix::fs::symlink;
        let (workspace, root, identity) = fixture();
        let metadata = workspace.path().metadata().unwrap();
        let workspace_identity = format!("{}:{}", metadata.dev(), metadata.ino());
        let sentinel = workspace.path().join("sentinel");
        std::fs::write(&sentinel, b"outside").unwrap();
        let outcome = exchange_retaining_displaced_with_hook(
            workspace.path(),
            &root,
            &identity,
            &workspace_identity,
            CustodyLayout::Workspace,
            "ffffffffffffffffffffffffffffffff",
            "target",
            b"old",
            b"new",
            |after| {
                if !after {
                    symlink(&sentinel, root.join("replacement-link")).unwrap();
                    std::fs::rename(root.join("replacement-link"), root.join("target")).unwrap();
                }
            },
        );
        assert!(matches!(outcome, EditOutcome::Uncertain(_)));
        let retained = workspace
            .path()
            .join(".phoenix-edit-ffffffffffffffffffffffffffffffff");
        assert!(std::fs::symlink_metadata(&retained)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_link(retained).unwrap(), sentinel);
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"outside");
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"new");
    }

    #[test]
    fn substituted_workspace_before_or_after_exchange_never_advertises_replacement() {
        use std::os::unix::fs::PermissionsExt;
        for after_exchange in [false, true] {
            let parent = tempfile::tempdir().unwrap();
            let workspace = parent.path().join("workspace");
            let moved = parent.path().join("moved");
            std::fs::create_dir(&workspace).unwrap();
            std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o700)).unwrap();
            let root = workspace.join("checkout");
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("target"), b"old").unwrap();
            let root_meta = root.metadata().unwrap();
            let root_identity = format!("{}:{}", root_meta.dev(), root_meta.ino());
            let workspace_meta = workspace.metadata().unwrap();
            let workspace_identity = format!("{}:{}", workspace_meta.dev(), workspace_meta.ino());
            let outcome = exchange_retaining_displaced_with_hook(
                &workspace,
                &root,
                &root_identity,
                &workspace_identity,
                CustodyLayout::Workspace,
                "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                "target",
                b"old",
                b"new",
                |after| {
                    if after == after_exchange {
                        std::fs::rename(&workspace, &moved).unwrap();
                        std::fs::create_dir(&workspace).unwrap();
                    }
                },
            );
            if after_exchange {
                assert!(matches!(outcome, EditOutcome::Uncertain(_)));
                assert_eq!(
                    std::fs::read(moved.join("checkout/target")).unwrap(),
                    b"new"
                );
                assert_eq!(
                    std::fs::read(moved.join(".phoenix-edit-eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"))
                        .unwrap(),
                    b"old"
                );
            } else {
                assert!(matches!(outcome, EditOutcome::Uncertain(_)));
                assert_eq!(
                    std::fs::read(moved.join("checkout/target")).unwrap(),
                    b"old"
                );
                assert_eq!(
                    std::fs::read(moved.join(".phoenix-edit-eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"))
                        .unwrap(),
                    b"new"
                );
            }
            assert!(!workspace
                .join(".phoenix-edit-eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee")
                .exists());
        }
    }

    #[test]
    fn existing_staging_name_is_uncertain_and_preserved() {
        let (workspace, root, identity) = fixture();
        let metadata = workspace.path().metadata().unwrap();
        let workspace_identity = format!("{}:{}", metadata.dev(), metadata.ino());
        let staged = workspace
            .path()
            .join(".phoenix-edit-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        std::fs::write(&staged, b"retained").unwrap();
        let outcome = exchange_retaining_displaced(
            workspace.path(),
            &root,
            &identity,
            &workspace_identity,
            CustodyLayout::Workspace,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "target",
            b"old",
            b"new",
        );
        assert!(matches!(outcome, EditOutcome::Uncertain(_)));
        assert_eq!(std::fs::read(staged).unwrap(), b"retained");
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"old");
    }

    #[test]
    fn crossing_owner_mode_change_is_conflict() {
        let (workspace, root, identity) = fixture();
        std::fs::set_permissions(root.join("target"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let metadata = workspace.path().metadata().unwrap();
        let workspace_identity = format!("{}:{}", metadata.dev(), metadata.ino());
        let outcome = exchange_retaining_displaced_with_hook(
            workspace.path(),
            &root,
            &identity,
            &workspace_identity,
            CustodyLayout::Workspace,
            "dddddddddddddddddddddddddddddddd",
            "target",
            b"old",
            b"new",
            |after| {
                if !after {
                    std::fs::set_permissions(
                        root.join("target"),
                        std::fs::Permissions::from_mode(0o644),
                    )
                    .unwrap();
                }
            },
        );
        assert!(matches!(outcome, EditOutcome::Exchanged { conflict: true }));
        assert_eq!(
            std::fs::read(
                workspace
                    .path()
                    .join(".phoenix-edit-dddddddddddddddddddddddddddddddd")
            )
            .unwrap(),
            b"old"
        );
        assert_eq!(
            root.join("target").metadata().unwrap().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn retained_inode_accepts_late_writes_through_original_descriptor() {
        let (workspace, root, identity) = fixture();
        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(root.join("target"))
            .unwrap();
        let outcome = exchange_retaining_displaced(
            workspace.path(),
            &root,
            &identity,
            &format!(
                "{}:{}",
                workspace.path().metadata().unwrap().dev(),
                workspace.path().metadata().unwrap().ino()
            ),
            CustodyLayout::Workspace,
            "cccccccccccccccccccccccccccccccc",
            "target",
            b"old",
            b"new",
        );
        assert!(matches!(
            outcome,
            EditOutcome::Exchanged { conflict: false }
        ));
        writer.write_all(b" late").unwrap();
        assert_eq!(
            std::fs::read(
                workspace
                    .path()
                    .join(".phoenix-edit-cccccccccccccccccccccccccccccccc")
            )
            .unwrap(),
            b"old late"
        );
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"new");
    }
}
