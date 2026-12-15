use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use fs2::FileExt;
use sha2::Digest as _;

use crate::db::project_root_capture::DirectoryIdentity;
use crate::db::{
    ProjectCompositionAuthority, ProjectCompositionLinkObjectIdentity,
    ProjectCompositionLinkReceipt,
};

#[derive(Debug)]
pub(super) enum CompositionCleanupError {
    Retryable(String),
    Conflict(String),
}

impl CompositionCleanupError {
    fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }
}

impl std::fmt::Display for CompositionCleanupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Retryable(message) | Self::Conflict(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for CompositionCleanupError {
    fn from(message: String) -> Self {
        Self::Retryable(message)
    }
}

impl From<&str> for CompositionCleanupError {
    fn from(message: &str) -> Self {
        Self::Retryable(message.to_owned())
    }
}

impl From<std::io::Error> for CompositionCleanupError {
    fn from(error: std::io::Error) -> Self {
        #[cfg(unix)]
        if matches!(
            error.raw_os_error(),
            Some(libc::ENOTDIR | libc::ELOOP | libc::EISDIR)
        ) {
            return Self::conflict(error.to_string());
        }
        Self::Retryable(error.to_string())
    }
}

pub(super) fn parent_identity(parent: &Path) -> Result<DirectoryIdentity, String> {
    let metadata = fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
    if !metadata.file_type().is_dir() {
        return Err("owned composition parent is not a real directory".into());
    }
    DirectoryIdentity::observe(parent).map_err(|e| e.to_string())
}

fn open_parent_directory(parent: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(parent)?;
    if !file.metadata()?.is_dir() {
        return Err(std::io::Error::from(std::io::ErrorKind::NotADirectory));
    }
    Ok(file)
}

fn identity_of_directory(file: &File) -> Result<DirectoryIdentity, String> {
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_dir() {
        return Err("owned composition parent is not a real directory".into());
    }
    let birth = metadata
        .created()
        .map_err(|e| e.to_string())?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(DirectoryIdentity {
            device: metadata.dev().to_string(),
            file: metadata.ino().to_string(),
            birth: format!("{}:{:09}", birth.as_secs(), birth.subsec_nanos()),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = birth;
        Err("owned composition parent identity is unavailable".into())
    }
}

fn open_child_directory(parent: &File, name: &CString) -> Result<File, String> {
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // SAFETY: openat returned a newly-owned file descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
    #[cfg(not(unix))]
    {
        let _ = (parent, name);
        Err("directory-relative composition is unavailable".into())
    }
}
const MAX_COMPOSITION_LINKS: usize = 4096;
const MAX_COMPOSITION_LINK_TEXT: usize = 16 * 1024;

fn validate_link_component(entry: &str) -> Result<CString, String> {
    if entry.is_empty()
        || entry.len() > MAX_COMPOSITION_LINK_TEXT
        || entry == "."
        || entry == ".."
        || entry.contains('/')
        || entry.contains('\\')
    {
        return Err("composition link entry is not a bounded single component".into());
    }
    CString::new(entry).map_err(|_| "composition link entry contains NUL".into())
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct LinuxStatxTimestamp {
    seconds: i64,
    nanoseconds: u32,
    _reserved: i32,
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct LinuxStatx {
    mask: u32,
    _block_size: u32,
    _attributes: u64,
    _link_count: u32,
    _uid: u32,
    _gid: u32,
    mode: u16,
    _reserved0: u16,
    inode: u64,
    _size: u64,
    _blocks: u64,
    _attributes_mask: u64,
    _access_time: LinuxStatxTimestamp,
    birth_time: LinuxStatxTimestamp,
    _change_time: LinuxStatxTimestamp,
    _modification_time: LinuxStatxTimestamp,
    _rdev_major: u32,
    _rdev_minor: u32,
    dev_major: u32,
    dev_minor: u32,
    mount_id: u64,
    _dio_memory_alignment: u32,
    _dio_offset_alignment: u32,
    _reserved1: [u64; 12],
}

#[cfg(target_os = "linux")]
const LINUX_STATX_INO: u32 = 0x0000_0100;
#[cfg(target_os = "linux")]
const LINUX_STATX_BTIME: u32 = 0x0000_0800;
#[cfg(target_os = "linux")]
const LINUX_STATX_TYPE: u32 = 0x0000_0001;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn link_identity_at(
    parent: &File,
    name: &CString,
) -> Result<ProjectCompositionLinkObjectIdentity, String> {
    #[cfg(target_os = "linux")]
    {
        let mut metadata = std::mem::MaybeUninit::<LinuxStatx>::zeroed();
        // SAFETY: metadata is writable, name is NUL terminated, and the descriptor is retained.
        // The local Linux UAPI layout avoids libc bindings that are absent on musl.
        let result = unsafe {
            libc::syscall(
                libc::SYS_statx,
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
                LINUX_STATX_TYPE | LINUX_STATX_INO | LINUX_STATX_BTIME,
                metadata.as_mut_ptr(),
            )
        };
        if result < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // SAFETY: statx succeeded and initialized the requested fields.
        let metadata = unsafe { metadata.assume_init() };
        if metadata.mask & LINUX_STATX_BTIME == 0 {
            return Err("composition link birth identity is unavailable".into());
        }
        if metadata.mask & (LINUX_STATX_TYPE | LINUX_STATX_INO)
            != (LINUX_STATX_TYPE | LINUX_STATX_INO)
        {
            return Err("composition link physical identity is unavailable".into());
        }
        if u32::from(metadata.mode) & libc::S_IFMT != libc::S_IFLNK {
            return Err("composition entry is not a symbolic link".into());
        }
        Ok(ProjectCompositionLinkObjectIdentity {
            device: format!("{}:{}", metadata.dev_major, metadata.dev_minor),
            file: metadata.inode.to_string(),
            birth: format!(
                "{}:{:09}",
                metadata.birth_time.seconds, metadata.birth_time.nanoseconds
            ),
        })
    }
    #[cfg(target_os = "macos")]
    {
        let mut metadata = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: metadata is writable and fstatat does not follow the final symlink.
        let result = unsafe {
            libc::fstatat(
                parent.as_raw_fd(),
                name.as_ptr(),
                metadata.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // SAFETY: fstatat succeeded and initialized the structure.
        let metadata = unsafe { metadata.assume_init() };
        if u32::from(metadata.st_mode) & libc::S_IFMT != libc::S_IFLNK {
            return Err("composition entry is not a symbolic link".into());
        }
        Ok(ProjectCompositionLinkObjectIdentity {
            device: metadata.st_dev.to_string(),
            file: metadata.st_ino.to_string(),
            birth: format!(
                "{}:{:09}",
                metadata.st_birthtime, metadata.st_birthtime_nsec
            ),
        })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn link_identity_at(
    _parent: &File,
    _name: &CString,
) -> Result<ProjectCompositionLinkObjectIdentity, String> {
    Err("directory-relative composition link identity is unavailable".into())
}

fn read_link_at(parent: &File, name: &CString) -> Result<Vec<u8>, String> {
    #[cfg(unix)]
    {
        let mut buffer = vec![0u8; MAX_COMPOSITION_LINK_TEXT + 1];
        // SAFETY: buffer is writable and name is a single NUL-terminated component.
        let size = unsafe {
            libc::readlinkat(
                parent.as_raw_fd(),
                name.as_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if size < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let size = usize::try_from(size).map_err(|error| error.to_string())?;
        if size > MAX_COMPOSITION_LINK_TEXT {
            return Err("composition link target exceeds the supported bound".into());
        }
        buffer.truncate(size);
        Ok(buffer)
    }
    #[cfg(not(unix))]
    {
        let _ = (parent, name);
        Err("directory-relative composition links are unavailable".into())
    }
}

fn enumerate_link_names(directory: &File) -> Result<Vec<Vec<u8>>, String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let dot = CString::new(".").expect("static directory component");
        let duplicate = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                dot.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if duplicate < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let stream = unsafe { libc::fdopendir(duplicate) };
        if stream.is_null() {
            unsafe { libc::close(duplicate) };
            return Err(std::io::Error::last_os_error().to_string());
        }
        let stream = DirectoryStream(stream);
        let mut names = Vec::new();
        loop {
            unsafe { clear_readdir_errno() };
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error().unwrap_or_default() != 0 {
                    return Err(error.to_string());
                }
                break;
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                names.push(name.to_vec());
                if names.len() > MAX_COMPOSITION_LINKS + 1 {
                    return Err("composition stage exceeds the supported link count".into());
                }
            }
        }
        drop(stream);
        Ok(names)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = directory;
        Err("directory-relative composition link inventory is unavailable".into())
    }
}

fn validate_link_receipts_in_directory(
    directory: &File,
    stage_identity: &DirectoryIdentity,
    receipts: &[ProjectCompositionLinkReceipt],
) -> Result<(), String> {
    if identity_of_directory(directory)? != *stage_identity {
        return Err("composition stage identity changed during link inventory".into());
    }
    let mut expected = std::collections::BTreeMap::new();
    for (ordinal, receipt) in receipts.iter().enumerate() {
        if receipt.ordinal != i64::try_from(ordinal).map_err(|error| error.to_string())? {
            return Err("composition link receipts are not a contiguous ordinal prefix".into());
        }
        let name = validate_link_component(&receipt.entry_path)?;
        if receipt.target_path.is_empty() || receipt.target_path.len() > MAX_COMPOSITION_LINK_TEXT {
            return Err("composition link target is absent or exceeds the supported bound".into());
        }
        if expected
            .insert(receipt.entry_path.as_bytes().to_vec(), receipt)
            .is_some()
        {
            return Err("composition link receipts contain duplicate entries".into());
        }
        let identity = link_identity_at(directory, &name)?;
        if identity != receipt.link_identity
            || read_link_at(directory, &name)? != receipt.target_path.as_bytes()
        {
            return Err("composition link does not match its durable receipt".into());
        }
        if link_identity_at(directory, &name)? != receipt.link_identity {
            return Err("composition link was replaced during receipt verification".into());
        }
    }
    let names = enumerate_link_names(directory)?;
    let links: Vec<_> = names
        .iter()
        .filter(|name| name.as_slice() != b".phoenix-owner")
        .collect();
    if links.len() != expected.len() || links.iter().any(|name| !expected.contains_key(*name)) {
        return Err(
            "composition stage link inventory contains absent receipts or extra entries".into(),
        );
    }
    Ok(())
}

pub(super) fn validate_project_composition_link_inventory(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    stage_identity: &DirectoryIdentity,
    receipts: &[ProjectCompositionLinkReceipt],
) -> Result<(), String> {
    if receipts.is_empty() || receipts.len() > MAX_COMPOSITION_LINKS {
        return Err("composition link receipts are absent or exceed the supported bound".into());
    }
    let (_, destination) = stage_path(authority, parent).map_err(|error| error.to_string())?;
    let parent_file = open_parent_directory(parent).map_err(|error| error.to_string())?;
    if identity_of_directory(&parent_file)? != authority.parent_identity {
        return Err("owned composition parent physical identity changed".into());
    }
    let destination_name = CString::new(destination.as_str()).map_err(|error| error.to_string())?;
    let directory = open_child_directory(&parent_file, &destination_name)?;
    if identity_of_directory(&directory)? != *stage_identity {
        return Err("composition destination identity changed during link inventory".into());
    }
    verify_owner_marker_fd(&directory, authority, false).map_err(|error| error.to_string())?;
    let mut expected = std::collections::BTreeMap::new();
    for (ordinal, receipt) in receipts.iter().enumerate() {
        if receipt.ordinal != i64::try_from(ordinal).map_err(|error| error.to_string())? {
            return Err("composition link receipts are not a contiguous ordinal prefix".into());
        }
        let name = validate_link_component(&receipt.entry_path)?;
        if receipt.target_path.is_empty() || receipt.target_path.len() > MAX_COMPOSITION_LINK_TEXT {
            return Err("composition link target is absent or exceeds the supported bound".into());
        }
        if expected
            .insert(receipt.entry_path.as_bytes().to_vec(), receipt)
            .is_some()
        {
            return Err("composition link receipts contain duplicate entries".into());
        }
        let identity = link_identity_at(&directory, &name)?;
        if identity != receipt.link_identity
            || read_link_at(&directory, &name)? != receipt.target_path.as_bytes()
        {
            return Err("composition link does not match its durable receipt".into());
        }
        if link_identity_at(&directory, &name)? != receipt.link_identity {
            return Err("composition link was replaced during receipt verification".into());
        }
    }
    let names = enumerate_link_names(&directory)?;
    let links: Vec<_> = names
        .iter()
        .filter(|name| name.as_slice() != b".phoenix-owner")
        .collect();
    if links.len() != expected.len() || links.iter().any(|name| !expected.contains_key(*name)) {
        return Err(
            "composition stage link inventory contains absent receipts or extra entries".into(),
        );
    }
    Ok(())
}

pub(super) struct WorkspaceEffectLock {
    _file: File,
    authority: ProjectCompositionAuthority,
}

impl WorkspaceEffectLock {
    fn matches(&self, authority: &ProjectCompositionAuthority) -> bool {
        self.authority == *authority
    }
}

mod link_creation_permit_private {
    pub trait Sealed {}

    impl Sealed for crate::db::ProjectCompositionLinkPermit {}
    #[cfg(test)]
    impl Sealed for () {}
}

pub(super) trait LinkCreationPermit: link_creation_permit_private::Sealed {}
impl LinkCreationPermit for crate::db::ProjectCompositionLinkPermit {}
#[cfg(test)]
impl LinkCreationPermit for () {}

#[allow(clippy::too_many_arguments)]
pub(super) fn create_project_composition_links<P: LinkCreationPermit>(
    authority: &ProjectCompositionAuthority,
    lock: &WorkspaceEffectLock,
    parent: &Path,
    stage_identity: &DirectoryIdentity,
    entries: &[(String, String)],
    existing_receipts: &[ProjectCompositionLinkReceipt],
    authorize: impl FnMut(usize) -> Result<P, String>,
    record: impl FnMut(P, &ProjectCompositionLinkReceipt) -> Result<(), String>,
) -> Result<Vec<ProjectCompositionLinkReceipt>, String> {
    if !lock.matches(authority) {
        return Err("workspace effect lock does not match composition authority".into());
    }
    create_project_composition_links_inner(
        authority,
        parent,
        stage_identity,
        entries,
        existing_receipts,
        authorize,
        record,
    )
}

#[cfg(test)]
pub(super) fn create_project_composition_links_without_lock<P: LinkCreationPermit>(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    stage_identity: &DirectoryIdentity,
    entries: &[(String, String)],
    existing_receipts: &[ProjectCompositionLinkReceipt],
    authorize: impl FnMut(usize) -> Result<P, String>,
    record: impl FnMut(P, &ProjectCompositionLinkReceipt) -> Result<(), String>,
) -> Result<Vec<ProjectCompositionLinkReceipt>, String> {
    create_project_composition_links_inner(
        authority,
        parent,
        stage_identity,
        entries,
        existing_receipts,
        authorize,
        record,
    )
}

#[allow(clippy::too_many_lines)]
fn create_project_composition_links_inner<P: LinkCreationPermit>(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    stage_identity: &DirectoryIdentity,
    entries: &[(String, String)],
    existing_receipts: &[ProjectCompositionLinkReceipt],
    mut authorize: impl FnMut(usize) -> Result<P, String>,
    mut record: impl FnMut(P, &ProjectCompositionLinkReceipt) -> Result<(), String>,
) -> Result<Vec<ProjectCompositionLinkReceipt>, String> {
    if entries.is_empty() || entries.len() > MAX_COMPOSITION_LINKS {
        return Err("composition links are absent or exceed the supported bound".into());
    }
    let (stage, _) = stage_path(authority, parent).map_err(|error| error.to_string())?;
    let parent_file = open_parent_directory(parent).map_err(|error| error.to_string())?;
    if identity_of_directory(&parent_file)? != authority.parent_identity {
        return Err("owned composition parent physical identity changed".into());
    }
    let stage_name = CString::new(
        stage
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("invalid stage name")?,
    )
    .map_err(|error| error.to_string())?;
    let destination_name = CString::new(
        Path::new(&authority.workspace_path)
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("invalid destination name")?,
    )
    .map_err(|error| error.to_string())?;
    if let Some(destination) =
        open_optional_child(&parent_file, &destination_name).map_err(|error| error.to_string())?
    {
        if open_optional_child(&parent_file, &stage_name)
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Err("composition destination and stage both exist".into());
        }
        if identity_of_directory(&destination)? != *stage_identity {
            return Err(
                "installed composition destination does not match the persisted stage identity"
                    .into(),
            );
        }
        verify_owner_marker_fd(&destination, authority, false)
            .map_err(|error| error.to_string())?;
        validate_link_receipts_in_directory(&destination, stage_identity, existing_receipts)?;
        if existing_receipts.len() != entries.len()
            || existing_receipts.iter().zip(entries).enumerate().any(
                |(ordinal, (receipt, (entry, target)))| {
                    i64::try_from(ordinal).ok() != Some(receipt.ordinal)
                        || receipt.entry_path != *entry
                        || receipt.target_path != *target
                },
            )
        {
            return Err(
                "installed composition destination lacks the complete planned receipt inventory"
                    .into(),
            );
        }
        return Ok(existing_receipts.to_vec());
    }
    let directory = open_child_directory(&parent_file, &stage_name)?;
    if identity_of_directory(&directory)? != *stage_identity {
        return Err("composition stage identity changed before link creation".into());
    }
    verify_owner_marker_fd(&directory, authority, false).map_err(|error| error.to_string())?;
    validate_link_receipts_in_directory(&directory, stage_identity, existing_receipts)?;
    if existing_receipts.len() > entries.len() {
        return Err("composition stage has more receipts than planned links".into());
    }
    if existing_receipts.iter().zip(entries).enumerate().any(
        |(ordinal, (receipt, (entry, target)))| {
            i64::try_from(ordinal).ok() != Some(receipt.ordinal)
                || receipt.entry_path.as_str() != entry.as_str()
                || receipt.target_path.as_str() != target.as_str()
        },
    ) {
        return Err("persisted composition receipts do not match the exact planned prefix".into());
    }
    let mut unique = std::collections::BTreeSet::new();
    for (entry, target) in entries {
        validate_link_component(entry)?;
        if target.is_empty()
            || target.len() > MAX_COMPOSITION_LINK_TEXT
            || target.as_bytes().contains(&0)
        {
            return Err("composition link target is absent or exceeds the supported bound".into());
        }
        if !unique.insert(entry.as_bytes().to_vec()) {
            return Err("composition link entries contain duplicates".into());
        }
    }
    let mut receipts = existing_receipts.to_vec();
    for (ordinal, (entry, target)) in entries.iter().enumerate().skip(existing_receipts.len()) {
        let name = validate_link_component(entry)?;
        if target.is_empty()
            || target.len() > MAX_COMPOSITION_LINK_TEXT
            || target.as_bytes().contains(&0)
        {
            return Err("composition link target is absent or exceeds the supported bound".into());
        }
        let permit = authorize(ordinal)?;
        if identity_of_directory(&directory)? != *stage_identity
            || parent_identity(parent)? != authority.parent_identity
        {
            return Err("composition parent or stage changed during link authorization".into());
        }
        #[cfg(unix)]
        {
            let target_c = CString::new(target.as_bytes()).map_err(|error| error.to_string())?;
            let result =
                unsafe { libc::symlinkat(target_c.as_ptr(), directory.as_raw_fd(), name.as_ptr()) };
            if result != 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
        }
        #[cfg(not(unix))]
        return Err("directory-relative composition links are unavailable".into());
        let receipt = ProjectCompositionLinkReceipt {
            ordinal: i64::try_from(ordinal).map_err(|error| error.to_string())?,
            entry_path: entry.clone(),
            target_path: target.clone(),
            link_identity: link_identity_at(&directory, &name)?,
        };
        if read_link_at(&directory, &name)? != target.as_bytes()
            || link_identity_at(&directory, &name)? != receipt.link_identity
        {
            return Err("composition link changed during creation".into());
        }
        directory.sync_all().map_err(|error| error.to_string())?;
        if link_identity_at(&directory, &name)? != receipt.link_identity {
            return Err("composition link was replaced before its receipt was recorded".into());
        }
        record(permit, &receipt)?;
        receipts.push(receipt);
    }
    Ok(receipts)
}

fn workspace_lock_path(parent: &Path, destination: &Path) -> PathBuf {
    let mut hash = sha2::Sha256::new();
    hash.update(destination.as_os_str().as_encoded_bytes());
    let lock_hash = hash
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            use std::fmt::Write as _;
            let _ = write!(output, "{byte:02x}");
            output
        });
    parent.join(format!(".workspace-{lock_hash}.lock"))
}

#[cfg(test)]
pub(super) fn workspace_lock_is_held(parent: &Path, destination: &Path) -> Result<bool, String> {
    let lock_path = workspace_lock_path(parent, destination);
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(lock_path).map_err(|e| e.to_string())?;
    match file.try_lock_exclusive() {
        Ok(()) => {
            FileExt::unlock(&file).map_err(|e| e.to_string())?;
            Ok(false)
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(true),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
fn open_workspace_lock_file(
    parent: &Path,
    destination: &Path,
) -> Result<File, CompositionCleanupError> {
    let lock_path = workspace_lock_path(parent, destination);
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&lock_path)?;
    if !file.metadata()?.is_file() {
        return Err(CompositionCleanupError::conflict(
            "workspace lock is not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(test)]
pub(super) fn acquire_workspace_lock(parent: &Path, destination: &Path) -> Result<File, String> {
    let file = open_workspace_lock_file(parent, destination).map_err(|error| error.to_string())?;
    FileExt::lock_exclusive(&file).map_err(|error| error.to_string())?;
    Ok(file)
}

#[cfg(test)]
pub(super) fn acquire_workspace_lock_for_cleanup(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    destination: &Path,
) -> Result<File, CompositionCleanupError> {
    acquire_workspace_lock_for_identity(&authority.parent_identity, parent, destination)
}

pub(super) fn acquire_workspace_lock_for_cleanup_with_contention_hook(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    destination: &Path,
    on_contention: impl FnOnce(),
) -> Result<File, CompositionCleanupError> {
    acquire_workspace_lock_with_contention_hook_for_identity(
        &authority.parent_identity,
        parent,
        destination,
        on_contention,
    )
}

pub(super) fn acquire_workspace_effect_lock(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
) -> Result<WorkspaceEffectLock, CompositionCleanupError> {
    let file = acquire_workspace_lock_for_identity(
        &authority.parent_identity,
        parent,
        Path::new(&authority.workspace_path),
    )?;
    Ok(WorkspaceEffectLock {
        _file: file,
        authority: authority.clone(),
    })
}

#[cfg(test)]
pub(super) fn acquire_workspace_effect_lock_with_contention_hook(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    on_contention: impl FnOnce(),
) -> Result<WorkspaceEffectLock, CompositionCleanupError> {
    let file = acquire_workspace_lock_with_contention_hook_for_identity(
        &authority.parent_identity,
        parent,
        Path::new(&authority.workspace_path),
        on_contention,
    )?;
    Ok(WorkspaceEffectLock {
        _file: file,
        authority: authority.clone(),
    })
}

pub(super) fn acquire_workspace_lock_for_identity(
    expected_parent_identity: &DirectoryIdentity,
    parent: &Path,
    destination: &Path,
) -> Result<File, CompositionCleanupError> {
    acquire_workspace_lock_with_contention_hook_for_identity(
        expected_parent_identity,
        parent,
        destination,
        || {},
    )
}

pub(super) fn acquire_workspace_lock_with_contention_hook_for_identity(
    expected_parent_identity: &DirectoryIdentity,
    parent: &Path,
    destination: &Path,
    on_contention: impl FnOnce(),
) -> Result<File, CompositionCleanupError> {
    let file =
        open_workspace_lock_file_for_identity(expected_parent_identity, parent, destination)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(file),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            on_contention();
            FileExt::lock_exclusive(&file)?;
            Ok(file)
        }
        Err(error) => Err(error.into()),
    }
}

fn open_workspace_lock_file_for_identity(
    expected_parent_identity: &DirectoryIdentity,
    parent: &Path,
    destination: &Path,
) -> Result<File, CompositionCleanupError> {
    let parent_file = open_parent_directory(parent)?;
    if identity_of_directory(&parent_file)? != *expected_parent_identity {
        return Err(CompositionCleanupError::conflict(
            "owned composition parent physical identity changed",
        ));
    }
    let lock_path = workspace_lock_path(parent, destination);
    let lock_name = CString::new(
        lock_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("invalid workspace lock name")?,
    )
    .map_err(|error| error.to_string())?;
    #[cfg(unix)]
    let file = {
        use std::os::fd::FromRawFd;
        // SAFETY: lock_name is one path component; parent_file is the verified directory.
        let fd = unsafe {
            libc::openat(
                parent_file.as_raw_fd(),
                lock_name.as_ptr(),
                libc::O_CREAT | libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: openat returned a newly-owned file descriptor.
        unsafe { File::from_raw_fd(fd) }
    };
    #[cfg(not(unix))]
    let file: File = return Err(CompositionCleanupError::conflict(
        "directory-relative composition cleanup is unavailable",
    ));
    if !file.metadata()?.is_file() {
        return Err(CompositionCleanupError::conflict(
            "workspace lock is not a regular file",
        ));
    }
    Ok(file)
}

fn stage_path(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
) -> Result<(PathBuf, String), CompositionCleanupError> {
    if parent_identity(parent)? != authority.parent_identity {
        return Err(CompositionCleanupError::conflict(
            "owned composition parent physical identity changed",
        ));
    }
    let destination = PathBuf::from(&authority.workspace_path);
    if destination.parent() != Some(parent) {
        return Err("composition destination escaped its managed parent".into());
    }
    let leaf = destination
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("composition destination has no valid leaf")?;
    Ok((
        parent.join(format!(".{leaf}.stage-{}", authority.ownership_token)),
        leaf.to_owned(),
    ))
}

fn marker(authority: &ProjectCompositionAuthority) -> String {
    format!(
        "{}\n{}\n{}\n{}\n",
        authority.request_id,
        authority.product_conversation_id,
        authority.plan_fingerprint,
        authority.ownership_token
    )
}

#[cfg(unix)]
fn open_new_child_file(parent: &File, name: &CString) -> std::io::Result<File> {
    use std::os::fd::FromRawFd;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(test)]
fn create_private_directory(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

pub(super) fn prepare_stage(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
) -> Result<DirectoryIdentity, String> {
    let (stage, leaf) = stage_path(authority, parent).map_err(|error| error.to_string())?;
    let parent_file = open_parent_directory(parent).map_err(|error| error.to_string())?;
    if identity_of_directory(&parent_file)? != authority.parent_identity {
        return Err("owned composition parent physical identity changed".into());
    }
    let stage_name = CString::new(
        stage
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid stage name")?,
    )
    .map_err(|error| error.to_string())?;
    let destination_name = CString::new(leaf).map_err(|error| error.to_string())?;
    if open_optional_child(&parent_file, &destination_name)
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Err("composition destination exists without a persisted stage identity".into());
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::mkdirat(parent_file.as_raw_fd(), stage_name.as_ptr(), 0o700) };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                return Err("composition stage exists without a persisted stage identity".into());
            }
            return Err(error.to_string());
        }
        let stage_file = open_child_directory(&parent_file, &stage_name)?;
        let marker_name = CString::new(".phoenix-owner").unwrap();
        let bytes = marker(authority);
        let mut owner =
            open_new_child_file(&stage_file, &marker_name).map_err(|error| error.to_string())?;
        owner
            .write_all(bytes.as_bytes())
            .map_err(|error| error.to_string())?;
        owner.sync_all().map_err(|error| error.to_string())?;
        stage_file.sync_all().map_err(|error| error.to_string())?;
        parent_file.sync_all().map_err(|error| error.to_string())?;
        verify_owned_directory_fd(&stage_file, authority, false)
            .map_err(|error| error.to_string())?;
        identity_of_directory(&stage_file)
    }
    #[cfg(not(unix))]
    {
        let _ = (parent_file, stage_name);
        Err("directory-relative composition is unavailable".into())
    }
}

#[cfg(test)]
pub(super) fn install(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    persisted_stage_identity: &DirectoryIdentity,
    authorize: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    install_with_receipts(
        authority,
        parent,
        persisted_stage_identity,
        &[],
        authorize,
        || Ok(()),
    )
}

pub(super) fn install_with_receipts(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    persisted_stage_identity: &DirectoryIdentity,
    receipts: &[ProjectCompositionLinkReceipt],
    authorize: impl FnOnce() -> Result<(), String>,
    validate_installed: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let (stage, leaf) = stage_path(authority, parent).map_err(|error| error.to_string())?;
    let parent_file = open_parent_directory(parent).map_err(|error| error.to_string())?;
    if identity_of_directory(&parent_file)? != authority.parent_identity {
        return Err("owned composition parent physical identity changed".into());
    }
    let source_name = CString::new(
        stage
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid stage name")?,
    )
    .map_err(|error| error.to_string())?;
    let destination_name = CString::new(leaf.as_str()).map_err(|error| error.to_string())?;
    if let Some(destination_file) =
        open_optional_child(&parent_file, &destination_name).map_err(|error| error.to_string())?
    {
        if identity_of_directory(&destination_file)? != *persisted_stage_identity {
            return Err(
                "composition destination identity does not match the persisted stage claim".into(),
            );
        }
        verify_owner_marker_fd(&destination_file, authority, false)
            .map_err(|error| error.to_string())?;
        if open_optional_child(&parent_file, &source_name)
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Err("composition destination and stage both exist".into());
        }
        validate_link_receipts_in_directory(&destination_file, persisted_stage_identity, receipts)?;
        authorize()?;
        if parent_identity(parent)? != authority.parent_identity {
            return Err("owned composition parent pathname was replaced before install".into());
        }
        let installed = open_child_directory(&parent_file, &destination_name)?;
        if identity_of_directory(&installed)? != *persisted_stage_identity {
            return Err(
                "composition destination identity changed during install authorization".into(),
            );
        }
        verify_owner_marker_fd(&installed, authority, false).map_err(|error| error.to_string())?;
        validate_link_receipts_in_directory(&installed, persisted_stage_identity, receipts)?;
        validate_installed()?;
        return Ok(());
    }
    let source_file = open_child_directory(&parent_file, &source_name)?;
    if identity_of_directory(&source_file)? != *persisted_stage_identity {
        return Err("composition stage identity changed before install".into());
    }
    verify_owner_marker_fd(&source_file, authority, false).map_err(|error| error.to_string())?;
    validate_link_receipts_in_directory(&source_file, persisted_stage_identity, receipts)?;

    authorize()?;
    if parent_identity(parent)? != authority.parent_identity {
        return Err("owned composition parent pathname was replaced before install".into());
    }
    let source_after_authorization = open_child_directory(&parent_file, &source_name)?;
    if identity_of_directory(&source_after_authorization)? != *persisted_stage_identity {
        return Err("composition stage identity changed during install authorization".into());
    }
    verify_owner_marker_fd(&source_after_authorization, authority, false)
        .map_err(|error| error.to_string())?;
    validate_link_receipts_in_directory(
        &source_after_authorization,
        persisted_stage_identity,
        receipts,
    )?;
    // SAFETY: both descriptors are the retained verified parent directory; names contain no NUL.
    let result = unsafe {
        super::exclusive_rename::renameat_exclusive(
            parent_file.as_raw_fd(),
            source_name.as_ptr(),
            parent_file.as_raw_fd(),
            destination_name.as_ptr(),
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    parent_file.sync_all().map_err(|e| e.to_string())?;
    let moved = open_child_directory(&parent_file, &destination_name)?;
    if identity_of_directory(&moved)? != *persisted_stage_identity {
        return Err("composition destination identity changed after rename".into());
    }
    verify_owner_marker_fd(&moved, authority, false).map_err(|error| error.to_string())?;
    validate_link_receipts_in_directory(&moved, persisted_stage_identity, receipts)?;
    validate_installed()?;
    Ok(())
}

#[cfg(unix)]
fn open_optional_child(
    parent: &File,
    name: &CString,
) -> Result<Option<File>, CompositionCleanupError> {
    use std::os::fd::FromRawFd;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd >= 0 {
        // SAFETY: openat returned a newly-owned file descriptor.
        return Ok(Some(unsafe { File::from_raw_fd(fd) }));
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::NotFound {
        Ok(None)
    } else {
        Err(error.into())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
unsafe fn clear_readdir_errno() {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: the libc errno pointer is thread-local and valid for this call.
        unsafe { *libc::__errno_location() = 0 };
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the libc errno pointer is thread-local and valid for this call.
        unsafe { *libc::__error() = 0 };
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct DirectoryStream(*mut libc::DIR);

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for DirectoryStream {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this wrapper uniquely owns the stream returned by fdopendir.
            unsafe { libc::closedir(self.0) };
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn verify_owner_marker_fd(
    directory: &File,
    authority: &ProjectCompositionAuthority,
    marker_may_be_missing: bool,
) -> Result<bool, CompositionCleanupError> {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::PermissionsExt;
    if directory.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(CompositionCleanupError::conflict(
            "composition cleanup target permissions are not private",
        ));
    }
    let marker_name = CString::new(".phoenix-owner").expect("static marker name");
    let marker_fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            marker_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if marker_fd < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            if marker_may_be_missing {
                return Ok(false);
            }
            return Err(CompositionCleanupError::conflict(
                "composition owner marker is missing before durable cleanup intent",
            ));
        }
        return Err(error.into());
    }
    // SAFETY: openat returned a newly-owned file descriptor.
    let marker_file = unsafe { File::from_raw_fd(marker_fd) };
    let metadata = marker_file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(CompositionCleanupError::conflict(
            "composition owner marker is not a private regular file",
        ));
    }
    let expected = marker(authority);
    let mut actual = Vec::with_capacity(expected.len());
    marker_file
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut actual)?;
    if actual != expected.as_bytes() {
        return Err(CompositionCleanupError::conflict(
            "composition owner marker does not match persisted authority",
        ));
    }
    Ok(true)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn verify_owner_marker_fd(
    _directory: &File,
    _authority: &ProjectCompositionAuthority,
    _marker_may_be_missing: bool,
) -> Result<bool, CompositionCleanupError> {
    Err("directory-relative composition cleanup is unavailable".into())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(
    clippy::too_many_lines,
    reason = "Descriptor-relative validation keeps marker and directory ownership checks atomic"
)]
fn verify_owned_directory_fd(
    directory: &File,
    authority: &ProjectCompositionAuthority,
    marker_may_be_missing: bool,
) -> Result<bool, CompositionCleanupError> {
    let marker_present = verify_owner_marker_fd(directory, authority, marker_may_be_missing)?;

    let duplicate = unsafe { libc::dup(directory.as_raw_fd()) };
    if duplicate < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let stream = unsafe { libc::fdopendir(duplicate) };
    if stream.is_null() {
        unsafe { libc::close(duplicate) };
        return Err(std::io::Error::last_os_error().into());
    }
    let stream = DirectoryStream(stream);
    let mut entries = Vec::new();
    loop {
        // readdir uses errno to distinguish end-of-directory from failure.
        unsafe { clear_readdir_errno() };
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error().unwrap_or_default() != 0 {
                return Err(error.into());
            }
            break;
        }
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            entries.push(name.to_bytes().to_vec());
        }
    }
    let raw_stream = stream.0;
    std::mem::forget(stream);
    if unsafe { libc::closedir(raw_stream) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if entries
        .iter()
        .any(|name| name.as_slice() != b".phoenix-owner")
        || entries.len() != usize::from(marker_present)
    {
        return Err(CompositionCleanupError::conflict(
            "composition cleanup target contains an unknown entry",
        ));
    }
    Ok(marker_present)
}

#[cfg(not(unix))]
fn open_optional_child(
    _parent: &File,
    _name: &CString,
) -> Result<Option<File>, CompositionCleanupError> {
    Err("directory-relative composition cleanup is unavailable".into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn verify_owned_directory_fd(
    _directory: &File,
    _authority: &ProjectCompositionAuthority,
    _marker_may_be_missing: bool,
) -> Result<bool, CompositionCleanupError> {
    Err("directory-relative composition cleanup is unavailable".into())
}

fn ensure_cleanup_parent_is_directory(parent: &Path) -> Result<(), CompositionCleanupError> {
    match fs::symlink_metadata(parent) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
        Ok(_) => Err(CompositionCleanupError::conflict(
            "owned composition parent is not a real directory",
        )),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {
            Err(CompositionCleanupError::conflict(error.to_string()))
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) fn validate_no_stage_for_cleanup(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
) -> Result<(), CompositionCleanupError> {
    ensure_cleanup_parent_is_directory(parent)?;
    let (stage, leaf) = stage_path(authority, parent)?;
    let stage_name = CString::new(
        stage
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("invalid stage name")?,
    )
    .map_err(|error| error.to_string())?;
    let destination_name = CString::new(leaf).map_err(|error| error.to_string())?;
    let parent_file = open_parent_directory(parent)?;
    if identity_of_directory(&parent_file)? != authority.parent_identity {
        return Err(CompositionCleanupError::conflict(
            "owned composition parent physical identity changed",
        ));
    }
    for name in [&stage_name, &destination_name] {
        if open_optional_child(&parent_file, name)?.is_some() {
            return Err(CompositionCleanupError::conflict(
                "composition target exists without a durable stage inode claim",
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_owned_for_cleanup(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    persisted_identity: &DirectoryIdentity,
    prior_intent_committed: bool,
) -> Result<(), CompositionCleanupError> {
    ensure_cleanup_parent_is_directory(parent)?;
    let (stage, leaf) = stage_path(authority, parent)?;
    let names = [
        CString::new(
            stage
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("invalid stage name")?,
        )
        .map_err(|e| e.to_string())?,
        CString::new(leaf).map_err(|e| e.to_string())?,
    ];
    let parent_file = open_parent_directory(parent)?;
    if identity_of_directory(&parent_file)? != authority.parent_identity {
        return Err(CompositionCleanupError::conflict(
            "owned composition parent physical identity changed",
        ));
    }
    let mut target = None;
    for name in &names {
        if let Some(directory) = open_optional_child(&parent_file, name)? {
            if identity_of_directory(&directory)? != *persisted_identity {
                return Err(CompositionCleanupError::conflict(
                    "composition cleanup target identity is not owned",
                ));
            }
            if target.is_some() {
                return Err(CompositionCleanupError::conflict(
                    "multiple composition cleanup targets exist",
                ));
            }
            target = Some(directory);
        }
    }
    match target {
        Some(directory) => {
            verify_owned_directory_fd(&directory, authority, prior_intent_committed)?;
        }
        None if prior_intent_committed => {}
        None => {
            return Err(CompositionCleanupError::conflict(
                "composition cleanup target is missing before durable cleanup intent",
            ));
        }
    }
    Ok(())
}

pub(super) fn remove_owned(
    authority: &ProjectCompositionAuthority,
    parent: &Path,
    persisted_identity: &DirectoryIdentity,
    cleanup_intent: bool,
) -> Result<(), CompositionCleanupError> {
    ensure_cleanup_parent_is_directory(parent)?;
    let (stage, leaf) = stage_path(authority, parent)?;
    let stage_name = CString::new(
        stage
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid stage name")?,
    )
    .map_err(|e| e.to_string())?;
    let destination_name = CString::new(leaf).map_err(|e| e.to_string())?;
    let parent_file = open_parent_directory(parent)?;
    if identity_of_directory(&parent_file)? != authority.parent_identity {
        return Err(CompositionCleanupError::conflict(
            "owned composition parent physical identity changed",
        ));
    }
    let mut target = None;
    for name in [&stage_name, &destination_name] {
        if let Some(directory) = open_optional_child(&parent_file, name)? {
            if identity_of_directory(&directory)? != *persisted_identity {
                return Err(CompositionCleanupError::conflict(
                    "composition cleanup target identity is not owned",
                ));
            }
            if target.is_some() {
                return Err(CompositionCleanupError::conflict(
                    "multiple composition cleanup targets exist",
                ));
            }
            target = Some((name.clone(), directory));
        }
    }
    let Some((leaf, directory)) = target else {
        return if cleanup_intent {
            parent_file.sync_all().map_err(Into::into)
        } else {
            Err(CompositionCleanupError::conflict(
                "composition cleanup target is missing before durable cleanup intent",
            ))
        };
    };
    let marker_present = verify_owned_directory_fd(&directory, authority, cleanup_intent)?;
    #[cfg(unix)]
    {
        if marker_present {
            let marker_name = CString::new(".phoenix-owner").expect("static marker name");
            // SAFETY: directory is the exact opened target and marker_name is a single component.
            let removed = unsafe { libc::unlinkat(directory.as_raw_fd(), marker_name.as_ptr(), 0) };
            if removed != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        // Reopen relative to the verified parent before removing its named child.
        let named = open_optional_child(&parent_file, &leaf)?
            .ok_or("composition cleanup target disappeared before removal")?;
        if identity_of_directory(&named)? != *persisted_identity {
            return Err(CompositionCleanupError::conflict(
                "composition cleanup target was replaced before removal",
            ));
        }
        verify_owned_directory_fd(&named, authority, true)?;
        // SAFETY: parent_file is the verified parent and leaf is a single path component.
        let removed =
            unsafe { libc::unlinkat(parent_file.as_raw_fd(), leaf.as_ptr(), libc::AT_REMOVEDIR) };
        if removed != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if open_optional_child(&parent_file, &leaf)?.is_some() {
            return Err("composition cleanup target remains after removal".into());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (parent_file, directory, leaf);
        return Err("directory-relative composition cleanup is unavailable".into());
    }
    parent_file.sync_all().map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, ProjectCompositionAuthority) {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("managed");
        fs::create_dir(&parent).unwrap();
        let authority = ProjectCompositionAuthority {
            request_id: "request".into(),
            product_conversation_id:
                phoenix_core::domain::product_conversation::ProductConversationId::parse("product")
                    .unwrap(),
            workspace_path: parent
                .join("product-workspace")
                .to_string_lossy()
                .into_owned(),
            plan_fingerprint: "a".repeat(64),
            ownership_token: "owner-token".into(),
            parent_identity: parent_identity(&parent).unwrap(),
        };
        (temp, authority)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_link_identity_uses_no_follow_inode_and_requires_birth_time() {
        use std::os::unix::fs::symlink;

        assert_eq!(std::mem::size_of::<LinuxStatx>(), 256);

        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let link = temp.path().join("link");
        fs::write(&target, b"target").unwrap();
        symlink(&target, &link).unwrap();

        let parent = open_parent_directory(temp.path()).unwrap();
        let name = CString::new("link").unwrap();
        let observed = link_identity_at(&parent, &name).unwrap();
        let link_metadata = fs::symlink_metadata(&link).unwrap();
        let target_metadata = fs::metadata(&target).unwrap();

        use std::os::unix::fs::MetadataExt;
        assert_eq!(observed.file, link_metadata.ino().to_string());
        assert_ne!(observed.file, target_metadata.ino().to_string());
        assert!(!observed.birth.is_empty());
        assert_eq!(observed, link_identity_at(&parent, &name).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn link_creation_rejects_a_workspace_effect_lock_for_another_authority() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        let lock = acquire_workspace_effect_lock(&authority, &parent).unwrap();
        let mut other_authority = authority.clone();
        other_authority.plan_fingerprint = "b".repeat(64);

        let result = create_project_composition_links(
            &other_authority,
            &lock,
            &parent,
            &stage_identity,
            &[("root-0".into(), "../sources/one".into())],
            &[],
            |_| Ok(()),
            |(), ()| Ok(()),
        );

        assert!(result
            .unwrap_err()
            .contains("does not match composition authority"));
    }

    #[cfg(unix)]
    #[test]
    fn link_creation_replays_only_the_exact_durable_receipt_prefix() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        let entries = vec![
            ("root-0".into(), "../sources/one".into()),
            ("root-1".into(), "../sources/two".into()),
        ];
        let mut durable = Vec::new();
        let interrupted = create_project_composition_links_without_lock(
            &authority,
            &parent,
            &stage_identity,
            &entries,
            &[],
            |ordinal| {
                if ordinal == 1 {
                    Err("simulated interruption after durable prefix".into())
                } else {
                    Ok(())
                }
            },
            |(), receipt| {
                durable.push(receipt.clone());
                Ok(())
            },
        );
        assert!(interrupted.is_err());
        assert_eq!(durable.len(), 1);
        let persisted_prefix = durable.clone();
        let replayed = create_project_composition_links_without_lock(
            &authority,
            &parent,
            &stage_identity,
            &entries,
            &persisted_prefix,
            |_| Ok(()),
            |(), receipt| {
                durable.push(receipt.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(replayed, durable);
        assert_eq!(replayed.len(), entries.len());
        install_with_receipts(
            &authority,
            &parent,
            &stage_identity,
            &replayed,
            || Ok(()),
            || Ok(()),
        )
        .unwrap();
        validate_project_composition_link_inventory(
            &authority,
            &parent,
            &stage_identity,
            &replayed,
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn link_creation_records_durable_receipts_and_inventory_rejects_extra_entries() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        let entries = vec![("root-0".into(), "../sources/one".into())];
        let mut authorizations = Vec::new();
        let mut recorded = Vec::new();
        let receipts = create_project_composition_links_without_lock(
            &authority,
            &parent,
            &stage_identity,
            &entries,
            &[],
            |ordinal| {
                authorizations.push(ordinal);
                Ok(())
            },
            |(), receipt| {
                recorded.push(receipt.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(authorizations, vec![0]);
        assert_eq!(receipts, recorded);
        install_with_receipts(
            &authority,
            &parent,
            &stage_identity,
            &receipts,
            || Ok(()),
            || Ok(()),
        )
        .unwrap();
        validate_project_composition_link_inventory(
            &authority,
            &parent,
            &stage_identity,
            &receipts,
        )
        .unwrap();

        let destination = Path::new(&authority.workspace_path);
        std::os::unix::fs::symlink("../unexpected", destination.join("extra")).unwrap();
        assert!(validate_project_composition_link_inventory(
            &authority,
            &parent,
            &stage_identity,
            &receipts,
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn installed_destination_replay_requires_matching_identity_and_complete_receipts() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        let entries = vec![("root-0".into(), "../sources/one".into())];
        let receipts = create_project_composition_links_without_lock(
            &authority,
            &parent,
            &stage_identity,
            &entries,
            &[],
            |_| Ok(()),
            |(), ()| Ok(()),
        )
        .unwrap();
        install_with_receipts(
            &authority,
            &parent,
            &stage_identity,
            &receipts,
            || Ok(()),
            || Ok(()),
        )
        .unwrap();

        assert_eq!(
            create_project_composition_links_without_lock::<()>(
                &authority,
                &parent,
                &stage_identity,
                &entries,
                &receipts,
                |_| panic!("installed replay must not authorize new links"),
                |(), ()| panic!("installed replay must not record new receipts"),
            )
            .unwrap(),
            receipts
        );
        validate_project_composition_link_inventory(
            &authority,
            &parent,
            &stage_identity,
            &receipts,
        )
        .unwrap();
        assert!(create_project_composition_links_without_lock(
            &authority,
            &parent,
            &stage_identity,
            &[("root-0".into(), "../sources/changed".into())],
            &receipts,
            |_| Ok(()),
            |(), ()| Ok(()),
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn install_replay_rejects_simultaneous_stage_and_destination() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        install(&authority, &parent, &identity, || Ok(())).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        create_private_directory(&stage).unwrap();
        fs::write(stage.join(".phoenix-owner"), marker(&authority)).unwrap();
        assert!(install(&authority, &parent, &identity, || Ok(())).is_err());
    }

    #[test]
    fn no_stage_cleanup_requires_both_exact_names_to_be_absent() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        validate_no_stage_for_cleanup(&authority, &parent).unwrap();

        let destination = Path::new(&authority.workspace_path);
        create_private_directory(destination).unwrap();
        assert!(matches!(
            validate_no_stage_for_cleanup(&authority, &parent),
            Err(CompositionCleanupError::Conflict(_))
        ));
        fs::remove_dir(destination).unwrap();

        let stage = parent.join(".product-workspace.stage-owner-token");
        create_private_directory(&stage).unwrap();
        assert!(matches!(
            validate_no_stage_for_cleanup(&authority, &parent),
            Err(CompositionCleanupError::Conflict(_))
        ));
    }

    #[test]
    fn cleanup_removes_exact_empty_stage_and_does_not_reinfer_missing_identity() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        remove_owned(&authority, &parent, &identity, true).unwrap();
        assert!(!stage.exists());
        remove_owned(&authority, &parent, &identity, true).unwrap();
        assert!(!Path::new(&authority.workspace_path).exists());
    }

    #[test]
    fn cleanup_transient_io_failures_remain_retryable_after_intent() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        fs::remove_dir_all(&parent).unwrap();

        assert!(matches!(
            remove_owned(&authority, &parent, &identity, true),
            Err(CompositionCleanupError::Retryable(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_classifies_symlinked_targets_and_owner_markers_as_conflicts() {
        use std::os::unix::fs::symlink;

        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();

        fs::remove_dir_all(&stage).unwrap();
        symlink(&outside, &stage).unwrap();
        assert!(matches!(
            remove_owned(&authority, &parent, &identity, true),
            Err(CompositionCleanupError::Conflict(_))
        ));
        assert!(outside.is_dir());
        fs::remove_file(&stage).unwrap();

        fs::write(&stage, "unowned file").unwrap();
        assert!(matches!(
            remove_owned(&authority, &parent, &identity, true),
            Err(CompositionCleanupError::Conflict(_))
        ));
        assert_eq!(fs::read_to_string(&stage).unwrap(), "unowned file");
        fs::remove_file(&stage).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_rejects_symlink_owner_marker_on_matching_stage_inode() {
        use std::os::unix::fs::symlink;

        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        fs::remove_file(stage.join(".phoenix-owner")).unwrap();
        symlink(
            temp.path().join("external-marker"),
            stage.join(".phoenix-owner"),
        )
        .unwrap();

        assert_eq!(
            identity_of_directory(&open_parent_directory(&stage).unwrap()).unwrap(),
            identity
        );
        assert!(matches!(
            remove_owned(&authority, &parent, &identity, true),
            Err(CompositionCleanupError::Conflict(_))
        ));
        assert!(stage.is_dir());
        assert!(!temp.path().join("external-marker").exists());
    }

    #[cfg(unix)]
    #[test]
    fn workspace_lock_replaced_parent_and_symlink_are_conflicts() {
        use std::os::unix::fs::symlink;

        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        fs::remove_dir(&parent).unwrap();
        fs::write(&parent, "replacement").unwrap();
        assert!(matches!(
            acquire_workspace_lock_for_cleanup(&authority, &parent, Path::new("/workspace")),
            Err(CompositionCleanupError::Conflict(_))
        ));

        fs::remove_file(&parent).unwrap();
        fs::create_dir(&parent).unwrap();
        let authority = ProjectCompositionAuthority {
            parent_identity: parent_identity(&parent).unwrap(),
            ..authority
        };
        let destination = parent.join("workspace");
        let lock_path = workspace_lock_path(&parent, &destination);
        symlink(temp.path().join("external-lock"), &lock_path).unwrap();
        assert!(matches!(
            acquire_workspace_lock_for_cleanup(&authority, &parent, &destination),
            Err(CompositionCleanupError::Conflict(_))
        ));

        fs::remove_file(&lock_path).unwrap();
        fs::create_dir(&lock_path).unwrap();
        assert!(matches!(
            acquire_workspace_lock_for_cleanup(&authority, &parent, &destination),
            Err(CompositionCleanupError::Conflict(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_lock_does_not_touch_replacement_directory_or_symlink_target() {
        use std::os::unix::fs::symlink;

        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let destination = PathBuf::from(&authority.workspace_path);
        let lock_path = workspace_lock_path(&parent, &destination);
        let original = temp.path().join("original-managed");
        fs::rename(&parent, &original).unwrap();
        fs::create_dir(&parent).unwrap();
        assert!(matches!(
            acquire_workspace_lock_for_cleanup(&authority, &parent, &destination),
            Err(CompositionCleanupError::Conflict(_))
        ));
        assert!(!lock_path.exists());

        fs::remove_dir(&parent).unwrap();
        let target = temp.path().join("external-target");
        fs::create_dir(&target).unwrap();
        let external_lock = target.join(lock_path.file_name().unwrap());
        fs::write(&external_lock, b"preserve me").unwrap();
        symlink(&target, &parent).unwrap();
        assert!(matches!(
            acquire_workspace_lock_for_cleanup(&authority, &parent, &destination),
            Err(CompositionCleanupError::Conflict(_) | CompositionCleanupError::Retryable(_))
        ));
        assert_eq!(fs::read(&external_lock).unwrap(), b"preserve me");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
    }

    #[test]
    fn cleanup_classifies_changed_parent_identity_as_conflict() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let original = temp.path().join("original-managed");
        fs::rename(&parent, &original).unwrap();
        fs::create_dir(&parent).unwrap();

        assert!(matches!(
            remove_owned(&authority, &parent, &identity, true),
            Err(CompositionCleanupError::Conflict(_))
        ));
        assert!(original
            .join(".product-workspace.stage-owner-token")
            .is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_classifies_replaced_parent_file_and_symlink_as_conflicts() {
        use std::os::unix::fs::symlink;

        for replacement in ["file", "symlink"] {
            let (temp, authority) = setup();
            let parent = temp.path().join("managed");
            let identity = prepare_stage(&authority, &parent).unwrap();
            fs::remove_dir_all(&parent).unwrap();
            if replacement == "file" {
                fs::write(&parent, "replacement").unwrap();
            } else {
                symlink(temp.path(), &parent).unwrap();
            }

            assert!(matches!(
                remove_owned(&authority, &parent, &identity, true),
                Err(CompositionCleanupError::Conflict(_))
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_rejects_fifo_owner_marker_without_blocking() {
        use std::os::unix::ffi::OsStrExt;

        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        let marker_path = stage.join(".phoenix-owner");
        fs::remove_file(&marker_path).unwrap();
        let marker_path_c = CString::new(marker_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(marker_path_c.as_ptr(), 0o600) }, 0);

        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = validate_owned_for_cleanup(&authority, &parent, &identity, true);
            tx.send(result).unwrap();
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(20));
        if result.is_err() {
            use std::os::unix::fs::OpenOptionsExt;
            let _unblock = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&marker_path)
                .unwrap();
            worker.join().unwrap();
            panic!("FIFO marker validation blocked");
        }
        worker.join().unwrap();
        assert!(matches!(
            result.unwrap(),
            Err(CompositionCleanupError::Conflict(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_rejects_oversized_owner_marker_without_unbounded_read() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        let mut oversized = marker(&authority).into_bytes();
        oversized.resize(64 * 1024, b'x');
        fs::write(stage.join(".phoenix-owner"), oversized).unwrap();

        assert!(matches!(
            validate_owned_for_cleanup(&authority, &parent, &identity, true),
            Err(CompositionCleanupError::Conflict(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_classifies_invalid_utf8_owner_marker_as_conflict() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        fs::write(stage.join(".phoenix-owner"), [0xff, 0xfe]).unwrap();

        assert!(matches!(
            remove_owned(&authority, &parent, &identity, true),
            Err(CompositionCleanupError::Conflict(_))
        ));
        assert!(stage.is_dir());
    }

    #[test]
    fn cleanup_refuses_replaced_or_nonempty_composition_targets() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        fs::rename(&stage, parent.join("old-stage")).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("keep"), "unknown").unwrap();
        assert!(matches!(
            remove_owned(&authority, &parent, &identity, true),
            Err(CompositionCleanupError::Conflict(_))
        ));
        assert_eq!(fs::read_to_string(stage.join("keep")).unwrap(), "unknown");
        fs::remove_dir_all(&stage).unwrap();
        fs::rename(parent.join("old-stage"), &stage).unwrap();
        fs::write(stage.join("unexpected"), "keep").unwrap();
        assert!(remove_owned(&authority, &parent, &identity, true).is_err());
        assert_eq!(
            fs::read_to_string(stage.join("unexpected")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn cleanup_reclaims_empty_identity_after_marker_unlink_crash_only_with_intent() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        fs::remove_file(stage.join(".phoenix-owner")).unwrap();
        assert!(remove_owned(&authority, &parent, &identity, false).is_err());
        remove_owned(&authority, &parent, &identity, true).unwrap();
        assert!(!stage.exists());
    }

    #[test]
    fn cleanup_requires_preexisting_intent_to_resume_missing_target_or_marker() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");

        assert!(validate_owned_for_cleanup(&authority, &parent, &identity, false).is_ok());
        fs::remove_file(stage.join(".phoenix-owner")).unwrap();
        assert!(validate_owned_for_cleanup(&authority, &parent, &identity, false).is_err());
        assert!(validate_owned_for_cleanup(&authority, &parent, &identity, true).is_ok());
        fs::remove_dir(&stage).unwrap();
        assert!(validate_owned_for_cleanup(&authority, &parent, &identity, false).is_err());
        assert!(validate_owned_for_cleanup(&authority, &parent, &identity, true).is_ok());
    }

    #[test]
    fn cleanup_replay_after_marker_unlink_requires_prior_intent() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        fs::remove_file(stage.join(".phoenix-owner")).unwrap();
        assert!(validate_owned_for_cleanup(&authority, &parent, &identity, false).is_err());
        validate_owned_for_cleanup(&authority, &parent, &identity, true).unwrap();
        remove_owned(&authority, &parent, &identity, true).unwrap();
        assert!(!stage.exists());
        validate_owned_for_cleanup(&authority, &parent, &identity, true).unwrap();
    }

    #[test]
    fn cleanup_removes_only_the_claimed_installed_destination() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        install(&authority, &parent, &identity, || Ok(())).unwrap();
        remove_owned(&authority, &parent, &identity, true).unwrap();
        assert!(!Path::new(&authority.workspace_path).exists());
    }

    #[test]
    fn exclusive_occupant_is_never_replaced() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let dest = PathBuf::from(&authority.workspace_path);
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("valuable"), "occupant").unwrap();
        let fake_identity = parent_identity(&dest).unwrap();
        assert!(install(&authority, &parent, &fake_identity, || Ok(())).is_err());
        assert_eq!(
            fs::read_to_string(dest.join("valuable")).unwrap(),
            "occupant"
        );
    }

    #[test]
    fn parent_replacement_after_identity_check_fences_install() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        let original_parent = temp.path().join("managed-original");
        let result = install(&authority, &parent, &stage_identity, || {
            fs::rename(&parent, &original_parent).map_err(|error| error.to_string())?;
            fs::create_dir(&parent).map_err(|error| error.to_string())?;
            Ok(())
        });
        assert!(result.is_err());
        assert!(!Path::new(&authority.workspace_path).exists());
        assert!(original_parent
            .join(".product-workspace.stage-owner-token")
            .is_dir());
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
    }

    #[test]
    fn stage_replaced_during_authorization_is_not_installed() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        let stage = parent.join(".product-workspace.stage-owner-token");
        let displaced_stage = parent.join("displaced-stage");
        let result = install(&authority, &parent, &stage_identity, || {
            fs::rename(&stage, &displaced_stage).map_err(|error| error.to_string())?;
            fs::create_dir(&stage).map_err(|error| error.to_string())?;
            fs::write(stage.join("valuable"), "preserve occupant")
                .map_err(|error| error.to_string())?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(
            fs::read_to_string(stage.join("valuable")).unwrap(),
            "preserve occupant"
        );
        assert!(displaced_stage.join(".phoenix-owner").is_file());
        assert!(!Path::new(&authority.workspace_path).exists());
    }

    #[test]
    fn persisted_stage_identity_allows_replay_and_destination_replay() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let lock = acquire_workspace_lock(&parent, Path::new(&authority.workspace_path)).unwrap();
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        install(&authority, &parent, &stage_identity, || Ok(())).unwrap();
        drop(lock);
        let successor_lock =
            acquire_workspace_lock(&parent, Path::new(&authority.workspace_path)).unwrap();
        install(&authority, &parent, &stage_identity, || Ok(())).unwrap();
        drop(successor_lock);
    }

    #[tokio::test]
    async fn workspace_lock_is_retained_by_blocking_work_after_join_abort() {
        use std::sync::{Arc, Barrier};
        use std::time::Duration;

        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let destination = PathBuf::from(&authority.workspace_path);
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let worker_entered = Arc::clone(&entered);
        let worker_release = Arc::clone(&release);
        let worker_parent = parent.clone();
        let worker_destination = destination.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let _lock = acquire_workspace_lock(&worker_parent, &worker_destination).unwrap();
            worker_entered.wait();
            worker_release.wait();
        });
        let rendezvous = tokio::task::spawn_blocking(move || entered.wait());
        rendezvous.await.unwrap();
        worker.abort();

        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel();
        let contender_parent = parent.clone();
        let contender_destination = destination.clone();
        let contender = tokio::task::spawn_blocking(move || {
            let _lock = acquire_workspace_lock(&contender_parent, &contender_destination).unwrap();
            let _ = acquired_tx.send(());
        });
        assert!(
            phoenix_time::timer::timeout(Duration::from_millis(50), acquired_rx)
                .await
                .is_err()
        );
        let _ = tokio::task::spawn_blocking(move || release.wait()).await;
        phoenix_time::timer::timeout(Duration::from_secs(5), contender)
            .await
            .expect("contender must acquire lock after owner exits")
            .unwrap();
    }

    #[test]
    fn authorization_failure_prevents_no_replace_rename() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let error = install(&authority, &parent, &identity, || {
            Err("claim expired".into())
        })
        .expect_err("stale claim must fence rename");
        assert_eq!(error, "claim expired");
        assert!(parent.join(".product-workspace.stage-owner-token").is_dir());
        assert!(!Path::new(&authority.workspace_path).exists());
    }

    #[test]
    fn replaced_destination_is_not_adopted_on_reopen() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage_identity = prepare_stage(&authority, &parent).unwrap();
        install(&authority, &parent, &stage_identity, || Ok(())).unwrap();
        let destination = PathBuf::from(&authority.workspace_path);
        fs::remove_file(destination.join(".phoenix-owner")).unwrap();
        fs::remove_dir(&destination).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("unrelated"), "keep").unwrap();

        assert!(install(&authority, &parent, &stage_identity, || Ok(())).is_err());
        assert_eq!(
            fs::read_to_string(destination.join("unrelated")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn cas_first_rename_finishes_after_revocation_without_rechecking_live_claim() {
        use std::sync::{Arc, Barrier};

        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let rendezvous = Arc::new(Barrier::new(2));
        let worker_rendezvous = rendezvous.clone();
        let destination = PathBuf::from(&authority.workspace_path);
        let worker = std::thread::spawn(move || {
            install(&authority, &parent, &identity, || {
                // Reaching this barrier represents the committed authorization CAS.
                worker_rendezvous.wait();
                worker_rendezvous.wait();
                Ok(())
            })
        });
        rendezvous.wait();
        // Revocation is ordered after the CAS but before the filesystem rename.
        rendezvous.wait();
        worker.join().unwrap().unwrap();
        assert!(destination.is_dir());
    }

    #[test]
    fn cancellation_before_authorization_prevents_rename() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let identity = prepare_stage(&authority, &parent).unwrap();
        let error = install(&authority, &parent, &identity, || {
            Err("claim cancelled before authorization".into())
        })
        .unwrap_err();
        assert_eq!(error, "claim cancelled before authorization");
        assert!(!Path::new(&authority.workspace_path).exists());
    }

    #[test]
    fn marker_alone_cannot_adopt_unclaimed_stage_or_destination() {
        let (temp, authority) = setup();
        let parent = temp.path().join("managed");
        let stage = parent.join(".product-workspace.stage-owner-token");
        create_private_directory(&stage).unwrap();
        fs::write(stage.join(".phoenix-owner"), marker(&authority)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                stage.join(".phoenix-owner"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        assert_eq!(
            prepare_stage(&authority, &parent).unwrap_err(),
            "composition stage exists without a persisted stage identity"
        );
        assert!(!Path::new(&authority.workspace_path).exists());

        fs::rename(&stage, &authority.workspace_path).unwrap();
        assert_eq!(
            prepare_stage(&authority, &parent).unwrap_err(),
            "composition destination exists without a persisted stage identity"
        );
        assert!(Path::new(&authority.workspace_path).is_dir());
    }
}
