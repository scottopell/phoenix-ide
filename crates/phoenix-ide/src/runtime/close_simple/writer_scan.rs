//! Positive-evidence external-writer scan for a retired worktree (REQ-WL-002e).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseWriterDetector {
    Descriptor,
    Cwd,
    Mapping,
}

impl CloseWriterDetector {
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Descriptor => "descriptor",
            Self::Cwd => "cwd",
            Self::Mapping => "mapping",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseDescriptorAccess {
    ReadOnly,
    WriteOnly,
    ReadWrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseFileWriteAccess {
    WriteOnly,
    ReadWrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseWriterAuthority {
    DirectoryDescriptor(CloseDescriptorAccess),
    WritableFile(CloseFileWriteAccess),
    WorkingDirectory,
    WritableSharedMapping,
}

impl CloseWriterAuthority {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseWriterGap {
    Unavailable,
    Malformed,
    ProcessChanged,
    DescriptorChanged,
    Unsupported,
}

impl CloseWriterGap {
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Malformed => "malformed",
            Self::ProcessChanged => "process_changed",
            Self::DescriptorChanged => "descriptor_changed",
            Self::Unsupported => "unsupported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CloseWriterProcess {
    pub pid: u32,
    pub incarnation: OpaqueIdentity,
    pub executable: std::path::PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CloseWriterObservation {
    Authority {
        detector: CloseWriterDetector,
        process: CloseWriterProcess,
        matched_path: std::path::PathBuf,
        authority: CloseWriterAuthority,
    },
    InspectionGap {
        detector: CloseWriterDetector,
        pid: Option<u32>,
        reason: CloseWriterGap,
    },
}

impl CloseWriterObservation {}

use std::path::{Path, PathBuf};

use phoenix_core::domain::close::OpaqueIdentity;

fn path_is_within(candidate: &Path, directory: &Path) -> bool {
    candidate == directory || candidate.starts_with(directory)
}

fn check_directory_deletion_deadline(deadline: Option<std::time::Instant>) -> Result<(), String> {
    if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
        return Err("descriptor-bound directory deletion exceeded its deadline".to_string());
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ExternalWriterEvidence {
    Observed(CloseWriterObservation),
    NoPositiveEvidence,
}

impl ExternalWriterEvidence {
    fn is_positive(&self) -> bool {
        matches!(
            self,
            Self::Observed(CloseWriterObservation::Authority { .. })
        )
    }

    // Preserve one representative unknown unless verified authority supersedes it.
    // Only the final observation is persisted, so it cannot conflict with the
    // immutable per-detector evidence key for this run.
    fn remember_gap(&mut self, evidence: Self) {
        if matches!(self, Self::NoPositiveEvidence)
            && matches!(
                evidence,
                Self::Observed(CloseWriterObservation::InspectionGap { .. })
            )
        {
            *self = evidence;
        }
    }
}

#[derive(Debug)]
enum WriterScanError {
    Gap(CloseWriterGap),
    Stopped(String),
}

impl From<CloseWriterGap> for WriterScanError {
    fn from(gap: CloseWriterGap) -> Self {
        Self::Gap(gap)
    }
}

fn writer_scan_check(deadline: std::time::Instant) -> Result<(), WriterScanError> {
    check_directory_deletion_deadline(Some(deadline)).map_err(WriterScanError::Stopped)
}

/// A failed entry must not mask an independent, well-formed match. The
/// process scan still has to revalidate the incarnation of any matched entry.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn scan_writer_entries<T, M>(
    entries: impl IntoIterator<Item = T>,
    deadline: std::time::Instant,
    mut inspect: impl FnMut(T) -> Result<Option<M>, WriterScanError>,
) -> Result<Option<M>, WriterScanError> {
    let mut entries = entries.into_iter();
    let mut gap = None;
    loop {
        writer_scan_check(deadline)?;
        let entry = entries.next();
        writer_scan_check(deadline)?;
        let Some(entry) = entry else {
            break;
        };
        let result = inspect(entry);
        writer_scan_check(deadline)?;
        match result {
            Ok(Some(authority)) => return Ok(Some(authority)),
            Ok(None) => {}
            Err(WriterScanError::Gap(reason)) => {
                gap.get_or_insert(reason);
            }
            Err(error @ WriterScanError::Stopped(_)) => return Err(error),
        }
    }
    gap.map_or(Ok(None), |reason| Err(WriterScanError::Gap(reason)))
}

fn writer_gap(
    detector: CloseWriterDetector,
    pid: Option<u32>,
    reason: CloseWriterGap,
) -> ExternalWriterEvidence {
    tracing::debug!(
        detector = detector.as_str(),
        pid,
        reason = reason.as_str(),
        "Close external writer inspection incomplete"
    );
    ExternalWriterEvidence::Observed(CloseWriterObservation::InspectionGap {
        detector,
        pid,
        reason,
    })
}

pub(crate) fn quarantine_has_external_writer_until(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    scan_writer_detectors(
        deadline,
        || quarantine_has_open_descriptors_until(path, deadline),
        || quarantine_has_process_cwd_until(path, deadline),
        || quarantine_has_writable_mappings_until(path, deadline),
    )
}

fn scan_writer_detectors(
    deadline: std::time::Instant,
    mut descriptor: impl FnMut() -> Result<ExternalWriterEvidence, String>,
    mut cwd: impl FnMut() -> Result<ExternalWriterEvidence, String>,
    mut mapping: impl FnMut() -> Result<ExternalWriterEvidence, String>,
) -> Result<ExternalWriterEvidence, String> {
    type Probe<'a> = dyn FnMut() -> Result<ExternalWriterEvidence, String> + 'a;
    let mut incomplete = ExternalWriterEvidence::NoPositiveEvidence;
    let probes: [&mut Probe<'_>; 3] = [&mut descriptor, &mut cwd, &mut mapping];
    for probe in probes {
        check_directory_deletion_deadline(Some(deadline))?;
        let evidence = probe()?;
        check_directory_deletion_deadline(Some(deadline))?;
        if evidence.is_positive() {
            return Ok(evidence);
        }
        incomplete.remember_gap(evidence);
    }
    Ok(incomplete)
}

#[cfg(target_os = "linux")]
fn quarantine_has_writable_mappings_in_until(
    path: &Path,
    proc_root: &Path,
    effective_uid: libc::uid_t,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    linux_writer_scan_until(
        path,
        proc_root,
        effective_uid,
        CloseWriterDetector::Mapping,
        deadline,
        |process, canonical| {
            writer_scan_check(deadline)?;
            let mappings_result = std::fs::read(process.join("maps"));
            writer_scan_check(deadline)?;
            let mappings = mappings_result.map_err(|_| CloseWriterGap::Unavailable)?;
            if mappings.is_empty() {
                return Ok(None);
            }
            let mappings = mappings.strip_suffix(b"\n").unwrap_or(&mappings);
            scan_writer_entries(mappings.split(|byte| *byte == b'\n'), deadline, |mapping| {
                use std::os::unix::ffi::OsStrExt;

                let mut remainder = mapping;
                let mut permissions = &[][..];
                for index in 0..5 {
                    remainder = remainder.trim_ascii_start();
                    if remainder.is_empty() {
                        return Err(CloseWriterGap::Malformed.into());
                    }
                    let end = remainder
                        .iter()
                        .position(u8::is_ascii_whitespace)
                        .unwrap_or(remainder.len());
                    if index == 1 {
                        permissions = &remainder[..end];
                    }
                    remainder = &remainder[end..];
                }
                let mapped_path =
                    PathBuf::from(std::ffi::OsStr::from_bytes(remainder.trim_ascii_start()));
                if permissions.len() != 4 {
                    return Err(CloseWriterGap::Malformed.into());
                }
                if permissions[1] == b'w'
                    && permissions[3] == b's'
                    && path_is_within(&mapped_path, canonical)
                {
                    return Ok(Some((
                        mapped_path,
                        CloseWriterAuthority::WritableSharedMapping,
                    )));
                }
                Ok(None)
            })
        },
    )
}

#[cfg(target_os = "macos")]
fn quarantine_has_writable_mappings_mac_until(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    use std::ffi::CStr;
    use std::mem::{size_of, MaybeUninit};
    use std::os::unix::ffi::OsStrExt as _;

    #[repr(C)]
    struct ProcRegionInfo {
        protection: u32,
        max_protection: u32,
        inheritance: u32,
        flags: u32,
        offset: u64,
        behavior: u32,
        user_wired_count: u32,
        user_tag: u32,
        pages_resident: u32,
        pages_shared_now_private: u32,
        pages_swapped_out: u32,
        pages_dirtied: u32,
        ref_count: u32,
        shadow_depth: u32,
        share_mode: u32,
        private_pages_resident: u32,
        shared_pages_resident: u32,
        object_id: u32,
        depth: u32,
        address: u64,
        size: u64,
    }

    #[repr(C)]
    struct ProcRegionWithPathInfo {
        region: ProcRegionInfo,
        vnode: libc::vnode_info_path,
    }

    const PROC_PIDREGIONPATHINFO: i32 = 8;
    mac_writer_scan_until(
        path,
        CloseWriterDetector::Mapping,
        deadline,
        |pid, canonical| {
            let mut address = 0_u64;
            let mut incomplete = None;
            loop {
                writer_scan_check(deadline)?;
                let mut info = MaybeUninit::<ProcRegionWithPathInfo>::zeroed();
                let bytes = unsafe {
                    libc::proc_pidinfo(
                        pid,
                        PROC_PIDREGIONPATHINFO,
                        address,
                        info.as_mut_ptr().cast(),
                        i32::try_from(size_of::<ProcRegionWithPathInfo>())
                            .expect("region path info fits i32"),
                    )
                };
                writer_scan_check(deadline)?;
                if bytes == 0
                    && address > 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL)
                {
                    return incomplete.map_or(Ok(None), |reason| Err(WriterScanError::Gap(reason)));
                }
                if bytes == 0 {
                    return Err(CloseWriterGap::Unavailable.into());
                }
                if usize::try_from(bytes).ok() != Some(size_of::<ProcRegionWithPathInfo>()) {
                    return Err(CloseWriterGap::Malformed.into());
                }
                // SAFETY: the complete C structure was initialized by the successful call.
                let info = unsafe { info.assume_init() };
                let next = info
                    .region
                    .address
                    .checked_add(info.region.size)
                    .ok_or(CloseWriterGap::Malformed)?;
                if next <= address {
                    return Err(CloseWriterGap::Malformed.into());
                }
                address = next;
                let path_bytes = info.vnode.vip_path.as_flattened();
                // SAFETY: reinterpret the initialized, bounded C character buffer as bytes.
                let path_bytes = unsafe {
                    std::slice::from_raw_parts(path_bytes.as_ptr().cast::<u8>(), path_bytes.len())
                };
                let Ok(mapped_path) = CStr::from_bytes_until_nul(path_bytes) else {
                    incomplete = Some(CloseWriterGap::Malformed);
                    continue;
                };
                let mapped_path =
                    PathBuf::from(std::ffi::OsStr::from_bytes(mapped_path.to_bytes()));
                if mac_mapping_is_writer(info.region.protection, info.region.share_mode)
                    && path_is_within(&mapped_path, canonical)
                {
                    return Ok(Some((
                        mapped_path,
                        CloseWriterAuthority::WritableSharedMapping,
                    )));
                }
            }
        },
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn quarantine_has_writable_mappings(_path: &Path) -> Result<ExternalWriterEvidence, String> {
    Err("writable memory-mapping inspection is unsupported on this platform".to_string())
}

#[cfg(target_os = "linux")]
fn quarantine_has_process_cwd_in_until(
    path: &Path,
    proc_root: &Path,
    effective_uid: libc::uid_t,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    linux_writer_scan_until(
        path,
        proc_root,
        effective_uid,
        CloseWriterDetector::Cwd,
        deadline,
        |process, canonical| {
            writer_scan_check(deadline)?;
            let cwd_result = std::fs::read_link(process.join("cwd"));
            writer_scan_check(deadline)?;
            let cwd = cwd_result.map_err(|_| CloseWriterGap::Unavailable)?;
            let repeated_result = std::fs::read_link(process.join("cwd"));
            writer_scan_check(deadline)?;
            let repeated = repeated_result.map_err(|_| CloseWriterGap::Unavailable)?;
            if cwd != repeated {
                return Err(CloseWriterGap::ProcessChanged.into());
            }
            Ok(path_is_within(&cwd, canonical)
                .then_some((cwd, CloseWriterAuthority::WorkingDirectory)))
        },
    )
}

#[cfg(target_os = "macos")]
fn macos_uid_pids_until(
    effective_uid: libc::uid_t,
    deadline: std::time::Instant,
) -> Result<Vec<i32>, WriterScanError> {
    macos_uid_pids_with_until(
        effective_uid,
        |selector, uid, buffer, buffer_bytes| unsafe {
            libc::proc_listpids(selector, uid, buffer, buffer_bytes)
        },
        deadline,
    )
}

#[cfg(target_os = "macos")]
fn macos_uid_pids_with_until(
    effective_uid: libc::uid_t,
    mut list: impl FnMut(u32, u32, *mut libc::c_void, i32) -> i32,
    deadline: std::time::Instant,
) -> Result<Vec<i32>, WriterScanError> {
    use std::mem::size_of;

    // XNU's PROC_UID_ONLY selector restricts the inventory before per-PID
    // inspection, avoiding EPERM on unrelated users' live processes.
    const PROC_UID_ONLY: u32 = 4;
    let mut capacity = 4096_usize;
    loop {
        writer_scan_check(deadline)?;
        let mut pids = vec![0_i32; capacity];
        let capacity_bytes = capacity
            .checked_mul(size_of::<i32>())
            .ok_or(WriterScanError::Gap(CloseWriterGap::Unavailable))?;
        let capacity_bytes_i32 = i32::try_from(capacity_bytes)
            .map_err(|_| WriterScanError::Gap(CloseWriterGap::Unavailable))?;
        writer_scan_check(deadline)?;
        let pid_bytes = list(
            PROC_UID_ONLY,
            effective_uid,
            pids.as_mut_ptr().cast(),
            capacity_bytes_i32,
        );
        writer_scan_check(deadline)?;
        if pid_bytes <= 0 {
            return Err(WriterScanError::Gap(CloseWriterGap::Unavailable));
        }
        let pid_bytes = usize::try_from(pid_bytes)
            .map_err(|_| WriterScanError::Gap(CloseWriterGap::Malformed))?;
        if pid_bytes < capacity_bytes {
            if !pid_bytes.is_multiple_of(size_of::<i32>()) {
                return Err(WriterScanError::Gap(CloseWriterGap::Malformed));
            }
            pids.truncate(pid_bytes / size_of::<i32>());
            return Ok(pids);
        }
        capacity = capacity
            .checked_mul(2)
            .filter(|capacity| *capacity <= 1_048_576)
            .ok_or(WriterScanError::Gap(CloseWriterGap::Unavailable))?;
    }
}

#[cfg(target_os = "macos")]
fn quarantine_has_process_cwd_mac_until(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    use std::ffi::CStr;
    use std::mem::{size_of, MaybeUninit};
    use std::os::unix::ffi::OsStrExt as _;

    mac_writer_scan_until(
        path,
        CloseWriterDetector::Cwd,
        deadline,
        |pid, canonical| {
            writer_scan_check(deadline)?;
            let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
            let bytes = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDVNODEPATHINFO,
                    0,
                    info.as_mut_ptr().cast(),
                    i32::try_from(size_of::<libc::proc_vnodepathinfo>())
                        .expect("vnode path info fits i32"),
                )
            };
            writer_scan_check(deadline)?;
            if bytes
                != i32::try_from(size_of::<libc::proc_vnodepathinfo>())
                    .expect("vnode path info size fits i32")
            {
                return Err(CloseWriterGap::Unavailable.into());
            }
            // SAFETY: the complete C structure was initialized above.
            let info = unsafe { info.assume_init() };
            let cwd_bytes = info.pvi_cdir.vip_path.as_flattened();
            // SAFETY: reinterpret the initialized bounded C path buffer as bytes.
            let cwd_bytes = unsafe {
                std::slice::from_raw_parts(cwd_bytes.as_ptr().cast::<u8>(), cwd_bytes.len())
            };
            let cwd =
                CStr::from_bytes_until_nul(cwd_bytes).map_err(|_| CloseWriterGap::Malformed)?;
            let cwd = PathBuf::from(std::ffi::OsStr::from_bytes(cwd.to_bytes()));
            Ok(path_is_within(&cwd, canonical)
                .then_some((cwd, CloseWriterAuthority::WorkingDirectory)))
        },
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn quarantine_has_process_cwd(_path: &Path) -> Result<ExternalWriterEvidence, String> {
    Err("process working-directory inspection is unsupported on this platform".to_string())
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LinuxProcessEffectiveUid(libc::uid_t);

#[cfg(target_os = "linux")]
impl LinuxProcessEffectiveUid {
    fn parse_status(status: &str) -> Result<Self, String> {
        let mut uid_lines = status.lines().filter_map(|line| line.strip_prefix("Uid:"));
        let uid_fields = uid_lines
            .next()
            .ok_or_else(|| "status has no Uid field".to_string())?;
        if uid_lines.next().is_some() {
            return Err("status has multiple Uid fields".to_string());
        }
        let uid_fields = uid_fields
            .split_ascii_whitespace()
            .map(|uid| {
                uid.parse::<libc::uid_t>()
                    .map_err(|error| format!("status UID is malformed: {error}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let [_real, effective_uid, _saved, _filesystem] = uid_fields.as_slice() else {
            return Err("status Uid field must contain exactly four credentials".to_string());
        };
        Ok(Self(*effective_uid))
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LinuxProcessOwner {
    Relevant,
    Unrelated,
    Zombie,
    Vanished,
}

#[cfg(target_os = "linux")]
fn linux_process_is_zombie(status: &str) -> Result<bool, String> {
    let mut fields = status
        .lines()
        .filter_map(|line| line.strip_prefix("State:"));
    let state = fields.next().ok_or("status State field is missing")?;
    if fields.next().is_some() {
        return Err("status State field is ambiguous".into());
    }
    match state.split_whitespace().next() {
        Some("Z") => Ok(true),
        Some("R" | "S" | "D" | "T" | "t" | "X" | "x" | "K" | "W" | "P" | "I") => Ok(false),
        _ => Err("status State field is malformed or unsupported".into()),
    }
}

#[cfg(target_os = "linux")]
fn linux_writer_io_diagnostic(operation: &str, path: &Path, error: &std::io::Error) {
    tracing::debug!(
        operation,
        path = %path.display(),
        error_kind = ?error.kind(),
        raw_os_error = ?error.raw_os_error(),
        "Linux Close writer scan I/O failed"
    );
}

#[cfg(target_os = "linux")]
fn linux_zombie_has_no_sibling_threads_until(
    process: &Path,
    status: &str,
    deadline: std::time::Instant,
) -> Result<(), WriterScanError> {
    writer_scan_check(deadline)?;
    let validate = |sample: &str| -> Result<(), WriterScanError> {
        let mut counts = sample
            .lines()
            .filter_map(|line| line.strip_prefix("Threads:"));
        if counts.next().map(str::trim) != Some("1")
            || counts.next().is_some()
            || !linux_process_is_zombie(sample).map_err(|error| {
                tracing::debug!(operation = "zombie_state_parse", path = %process.display(), %error);
                CloseWriterGap::Unavailable
            })?
        {
            tracing::debug!(operation = "zombie_single_thread_validate", path = %process.display());
            return Err(CloseWriterGap::Unavailable.into());
        }
        Ok(())
    };
    validate(status)?;
    // A zombie group leader can coexist with live sibling threads. Only exclude
    // the single-task group, never infer absence from the leader's state alone.
    writer_scan_check(deadline)?;
    let inventory = std::fs::read_dir(process.join("task"));
    writer_scan_check(deadline)?;
    let mut tasks = inventory.map_err(|error| {
        linux_writer_io_diagnostic("zombie_task_read_dir", &process.join("task"), &error);
        CloseWriterGap::Unavailable
    })?;
    writer_scan_check(deadline)?;
    let task_result = tasks.next();
    writer_scan_check(deadline)?;
    let task = task_result
        .ok_or_else(|| {
            tracing::debug!(operation = "zombie_task_inventory_empty", path = %process.display());
            CloseWriterGap::Unavailable
        })?
        .map_err(|error| {
            linux_writer_io_diagnostic("zombie_task_entry", &process.join("task"), &error);
            CloseWriterGap::Unavailable
        })?;
    if Some(task.file_name().as_os_str()) != process.file_name() {
        tracing::debug!(
            operation = "zombie_task_identity",
            path = %process.display(),
            task = ?task.file_name()
        );
        return Err(CloseWriterGap::Unavailable.into());
    }
    writer_scan_check(deadline)?;
    let sibling = tasks.next();
    writer_scan_check(deadline)?;
    if sibling.is_some() {
        if let Some(Err(error)) = &sibling {
            linux_writer_io_diagnostic("zombie_sibling_entry", &process.join("task"), error);
        }
        tracing::debug!(operation = "zombie_sibling_present", path = %process.display());
        return Err(CloseWriterGap::Unavailable.into());
    }
    writer_scan_check(deadline)?;
    let after_result = std::fs::read_to_string(process.join("status"));
    writer_scan_check(deadline)?;
    let after = after_result.map_err(|error| {
        linux_writer_io_diagnostic("zombie_status_reread", &process.join("status"), &error);
        CloseWriterGap::Unavailable
    })?;
    validate(&after)?;
    if LinuxProcessEffectiveUid::parse_status(status).map_err(|error| {
        tracing::debug!(operation = "zombie_uid_parse_before", path = %process.display(), %error);
        CloseWriterGap::Unavailable
    })? != LinuxProcessEffectiveUid::parse_status(&after).map_err(|error| {
        tracing::debug!(operation = "zombie_uid_parse_after", path = %process.display(), %error);
        CloseWriterGap::Unavailable
    })? {
        tracing::debug!(operation = "zombie_uid_changed", path = %process.display());
        return Err(CloseWriterGap::Unavailable.into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_process_owner_until(
    process: &std::fs::DirEntry,
    effective_uid: libc::uid_t,
    inventory: &str,
    deadline: std::time::Instant,
) -> Result<LinuxProcessOwner, WriterScanError> {
    writer_scan_check(deadline)?;
    let status_result = std::fs::read_to_string(process.path().join("status"));
    writer_scan_check(deadline)?;
    let status = match status_result {
        Ok(status) => status,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            linux_writer_io_diagnostic("owner_status_read", &process.path().join("status"), &error);
            return Ok(LinuxProcessOwner::Vanished);
        }
        Err(error) => {
            linux_writer_io_diagnostic("owner_status_read", &process.path().join("status"), &error);
            tracing::debug!(
                "cannot attribute process {} {inventory} inventory from kernel credentials: {error}",
                process.file_name().to_string_lossy()
            );
            return Err(CloseWriterGap::Unavailable.into());
        }
    };
    let process_effective_uid =
        LinuxProcessEffectiveUid::parse_status(&status).map_err(|error| {
            tracing::debug!(
                operation = "owner_uid_parse",
                path = %process.path().join("status").display(),
                "cannot attribute process {} {inventory} inventory from kernel credentials: {error}",
                process.file_name().to_string_lossy()
            );
            CloseWriterGap::Unavailable
        })?;

    // The scanned proc files use `PTRACE_MODE_READ_FSCREDS`: Linux compares the
    // scanner's filesystem UID with the target's real, effective, and saved UIDs.
    // Effective UID is Phoenix's process-ownership boundary; unlike proc-dir inode
    // ownership, it is not rewritten to root when a same-user target is nondumpable.
    Ok(
        if process_effective_uid == LinuxProcessEffectiveUid(effective_uid) {
            // Exclude only a positively single-task zombie, not a zombie leader
            // whose live sibling threads may still retain shared write authority.
            if linux_process_is_zombie(&status).map_err(|error| {
                tracing::debug!(
                    operation = "owner_state_parse",
                    path = %process.path().join("status").display(),
                    inventory,
                    ?process_effective_uid,
                    %error
                );
                CloseWriterGap::Unavailable
            })? {
                linux_zombie_has_no_sibling_threads_until(&process.path(), &status, deadline)?;
                LinuxProcessOwner::Zombie
            } else {
                LinuxProcessOwner::Relevant
            }
        } else {
            LinuxProcessOwner::Unrelated
        },
    )
}

#[cfg(target_os = "linux")]
fn linux_writer_process_until(
    process: &Path,
    boot_id: &str,
    deadline: std::time::Instant,
) -> Result<CloseWriterProcess, WriterScanError> {
    writer_scan_check(deadline)?;
    let pid = process
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.parse().ok())
        .ok_or_else(|| {
            tracing::debug!(operation = "process_pid_parse", path = %process.display());
            CloseWriterGap::Malformed
        })?;
    writer_scan_check(deadline)?;
    let stat_result = std::fs::read_to_string(process.join("stat"));
    writer_scan_check(deadline)?;
    let stat = stat_result.map_err(|error| {
        linux_writer_io_diagnostic("process_stat_read", &process.join("stat"), &error);
        CloseWriterGap::Unavailable
    })?;
    let (_, tail) = stat.rsplit_once(')').ok_or_else(|| {
        tracing::debug!(operation = "process_stat_tail_parse", pid, path = %process.display());
        CloseWriterGap::Malformed
    })?;
    let start_ticks = tail
        .split_whitespace()
        .nth(19)
        .ok_or_else(|| {
            tracing::debug!(operation = "process_start_ticks_missing", pid, path = %process.display());
            CloseWriterGap::Malformed
        })?
        .parse::<u64>()
        .map_err(|error| {
            tracing::debug!(
                operation = "process_start_ticks_parse",
                pid,
                path = %process.display(),
                %error
            );
            CloseWriterGap::Malformed
        })?;
    writer_scan_check(deadline)?;
    let executable_result = std::fs::read_link(process.join("exe"));
    writer_scan_check(deadline)?;
    let executable = executable_result.map_err(|error| {
        linux_writer_io_diagnostic("process_exe_read_link", &process.join("exe"), &error);
        tracing::debug!(operation = "process_identity_incomplete", pid, start_ticks);
        CloseWriterGap::Unavailable
    })?;
    Ok(CloseWriterProcess {
        pid,
        incarnation: OpaqueIdentity::parse(format!("{boot_id}:{start_ticks}")).map_err(|_| {
            tracing::debug!(operation = "process_incarnation_parse", pid, start_ticks);
            CloseWriterGap::Malformed
        })?,
        executable,
    })
}

#[cfg(target_os = "linux")]
fn linux_writer_scan_until(
    path: &Path,
    proc_root: &Path,
    effective_uid: libc::uid_t,
    detector: CloseWriterDetector,
    deadline: std::time::Instant,
    mut inspect: impl FnMut(
        &Path,
        &Path,
    ) -> Result<Option<(PathBuf, CloseWriterAuthority)>, WriterScanError>,
) -> Result<ExternalWriterEvidence, String> {
    let canonical = linux_writer_target_until(path, deadline)?;
    let (boot_id, mut processes) = match linux_writer_inventory_until(proc_root, deadline) {
        Ok(inventory) => inventory,
        Err(WriterScanError::Stopped(message)) => return Err(message),
        Err(WriterScanError::Gap(reason)) => return Ok(writer_gap(detector, None, reason)),
    };
    let mut incomplete = ExternalWriterEvidence::NoPositiveEvidence;
    loop {
        check_directory_deletion_deadline(Some(deadline))?;
        let next = processes.next();
        check_directory_deletion_deadline(Some(deadline))?;
        let Some(process_result) = next else {
            break;
        };
        let process = match process_result {
            Ok(process) => process,
            Err(error) => {
                linux_writer_io_diagnostic("process_inventory_entry", proc_root, &error);
                incomplete.remember_gap(writer_gap(detector, None, CloseWriterGap::Unavailable));
                continue;
            }
        };
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        match linux_writer_candidate_until(&process, effective_uid, detector, pid, deadline) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(WriterScanError::Stopped(message)) => return Err(message),
            Err(WriterScanError::Gap(reason)) => {
                incomplete.remember_gap(writer_gap(detector, Some(pid), reason));
                continue;
            }
        }
        let before = match linux_writer_identity_before_until(
            &process.path(),
            boot_id.trim(),
            detector,
            pid,
            deadline,
        ) {
            Ok(identity) => identity,
            Err(WriterScanError::Stopped(message)) => return Err(message),
            Err(WriterScanError::Gap(reason)) => {
                incomplete.remember_gap(writer_gap(detector, Some(pid), reason));
                continue;
            }
        };
        let observed_result = inspect(&process.path(), &canonical);
        check_directory_deletion_deadline(Some(deadline))?;
        let observed = match observed_result {
            Ok(observed) => observed,
            Err(WriterScanError::Stopped(message)) => return Err(message),
            Err(WriterScanError::Gap(reason)) => {
                tracing::debug!(
                    operation = "inspect_process",
                    detector = detector.as_str(),
                    pid,
                    ?before,
                    ?reason
                );
                incomplete.remember_gap(writer_gap(detector, Some(pid), reason));
                continue;
            }
        };
        if !linux_writer_process_still_matches_until(
            &process,
            boot_id.trim(),
            effective_uid,
            detector,
            deadline,
            &before,
        )? {
            incomplete.remember_gap(writer_gap(
                detector,
                Some(pid),
                CloseWriterGap::ProcessChanged,
            ));
            continue;
        }
        if let Some((matched_path, authority)) = observed {
            check_directory_deletion_deadline(Some(deadline))?;
            return Ok(ExternalWriterEvidence::Observed(
                CloseWriterObservation::Authority {
                    detector,
                    process: before,
                    matched_path,
                    authority,
                },
            ));
        }
    }
    check_directory_deletion_deadline(Some(deadline))?;
    Ok(incomplete)
}

#[cfg(target_os = "linux")]
fn linux_writer_candidate_until(
    process: &std::fs::DirEntry,
    effective_uid: libc::uid_t,
    detector: CloseWriterDetector,
    pid: u32,
    deadline: std::time::Instant,
) -> Result<bool, WriterScanError> {
    let owner = linux_process_owner_until(process, effective_uid, detector.as_str(), deadline);
    writer_scan_check(deadline)?;
    match owner {
        Ok(LinuxProcessOwner::Relevant) => Ok(true),
        Ok(LinuxProcessOwner::Unrelated | LinuxProcessOwner::Zombie) => Ok(false),
        Err(WriterScanError::Stopped(message)) => Err(WriterScanError::Stopped(message)),
        result => {
            tracing::debug!(
                operation = "owner_before",
                detector = detector.as_str(),
                pid,
                ?result
            );
            Err(WriterScanError::Gap(CloseWriterGap::Unavailable))
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_writer_identity_before_until(
    process: &Path,
    boot_id: &str,
    detector: CloseWriterDetector,
    pid: u32,
    deadline: std::time::Instant,
) -> Result<CloseWriterProcess, WriterScanError> {
    let before_result = linux_writer_process_until(process, boot_id, deadline);
    writer_scan_check(deadline)?;
    if let Err(WriterScanError::Gap(reason)) = &before_result {
        tracing::debug!(
            operation = "identity_before",
            detector = detector.as_str(),
            pid,
            ?reason
        );
    }
    before_result
}

#[cfg(target_os = "linux")]
fn linux_writer_target_until(path: &Path, deadline: std::time::Instant) -> Result<PathBuf, String> {
    check_directory_deletion_deadline(Some(deadline))?;
    let canonical_result = path.canonicalize();
    check_directory_deletion_deadline(Some(deadline))?;
    let canonical =
        canonical_result.map_err(|error| format!("cannot bind Close writer target: {error}"))?;
    Ok(canonical)
}

#[cfg(target_os = "linux")]
fn linux_writer_inventory_until(
    proc_root: &Path,
    deadline: std::time::Instant,
) -> Result<(String, std::fs::ReadDir), WriterScanError> {
    writer_scan_check(deadline)?;
    let boot_result = std::fs::read_to_string(proc_root.join("sys/kernel/random/boot_id"));
    writer_scan_check(deadline)?;
    let boot_id = match boot_result {
        Ok(boot_id) => boot_id,
        Err(error) => {
            linux_writer_io_diagnostic(
                "boot_id_read",
                &proc_root.join("sys/kernel/random/boot_id"),
                &error,
            );
            return Err(CloseWriterGap::Unavailable.into());
        }
    };
    if boot_id.trim().is_empty() {
        tracing::debug!(operation = "boot_id_empty", path = %proc_root.display());
        return Err(CloseWriterGap::Malformed.into());
    }
    writer_scan_check(deadline)?;
    let inventory = std::fs::read_dir(proc_root);
    writer_scan_check(deadline)?;
    let processes = match inventory {
        Ok(processes) => processes,
        Err(error) => {
            linux_writer_io_diagnostic("process_read_dir", proc_root, &error);
            return Err(CloseWriterGap::Unavailable.into());
        }
    };
    Ok((boot_id, processes))
}

#[cfg(target_os = "linux")]
fn linux_writer_process_still_matches_until(
    process: &std::fs::DirEntry,
    boot_id: &str,
    effective_uid: libc::uid_t,
    detector: CloseWriterDetector,
    deadline: std::time::Instant,
    before: &CloseWriterProcess,
) -> Result<bool, String> {
    let after = linux_writer_process_until(&process.path(), boot_id, deadline);
    check_directory_deletion_deadline(Some(deadline))?;
    let after = match after {
        Err(WriterScanError::Stopped(message)) => return Err(message),
        result => result,
    };
    let owner_after =
        linux_process_owner_until(process, effective_uid, detector.as_str(), deadline);
    check_directory_deletion_deadline(Some(deadline))?;
    let owner_after = match owner_after {
        Err(WriterScanError::Stopped(message)) => return Err(message),
        result => result,
    };
    if !matches!(after, Ok(ref identity) if identity == before)
        || !matches!(owner_after, Ok(LinuxProcessOwner::Relevant))
    {
        tracing::debug!(
            operation = "process_revalidation",
            detector = detector.as_str(),
            pid = before.pid,
            ?before,
            ?after,
            ?owner_after
        );
        return Ok(false);
    }
    Ok(true)
}

fn descriptor_authority(
    is_directory: bool,
    is_regular_file: bool,
    access: CloseDescriptorAccess,
) -> Option<CloseWriterAuthority> {
    if is_directory {
        return Some(CloseWriterAuthority::DirectoryDescriptor(access));
    }
    if !is_regular_file {
        return None;
    }
    match access {
        CloseDescriptorAccess::ReadOnly => None,
        CloseDescriptorAccess::WriteOnly => Some(CloseWriterAuthority::WritableFile(
            CloseFileWriteAccess::WriteOnly,
        )),
        CloseDescriptorAccess::ReadWrite => Some(CloseWriterAuthority::WritableFile(
            CloseFileWriteAccess::ReadWrite,
        )),
    }
}

#[cfg(target_os = "linux")]
fn linux_fd_access(info: &str) -> Result<CloseDescriptorAccess, CloseWriterGap> {
    let mut flags = info.lines().filter_map(|line| line.strip_prefix("flags:"));
    let value = flags.next().ok_or(CloseWriterGap::Malformed)?;
    if flags.next().is_some() {
        return Err(CloseWriterGap::Malformed);
    }
    let value = u32::from_str_radix(value.trim(), 8).map_err(|_| CloseWriterGap::Malformed)?;
    match value & 3 {
        0 => Ok(CloseDescriptorAccess::ReadOnly),
        1 => Ok(CloseDescriptorAccess::WriteOnly),
        2 => Ok(CloseDescriptorAccess::ReadWrite),
        _ => Err(CloseWriterGap::Malformed),
    }
}

#[cfg(target_os = "linux")]
fn quarantine_has_open_descriptors_with_info_reader_until_scoped(
    path: &Path,
    proc_root: &Path,
    deadline: std::time::Instant,
    mut read_info: impl FnMut(&Path) -> std::io::Result<String>,
) -> Result<ExternalWriterEvidence, String> {
    // SAFETY: geteuid has no preconditions.
    let effective_uid = unsafe { libc::geteuid() };
    linux_writer_scan_until(
        path,
        proc_root,
        effective_uid,
        CloseWriterDetector::Descriptor,
        deadline,
        |process, canonical| {
            writer_scan_check(deadline)?;
            let inventory = std::fs::read_dir(process.join("fd"));
            writer_scan_check(deadline)?;
            let descriptors = inventory.map_err(|error| {
                linux_writer_io_diagnostic("fd_read_dir", &process.join("fd"), &error);
                CloseWriterGap::Unavailable
            })?;
            scan_writer_entries(descriptors, deadline, |descriptor_result| {
                let descriptor = descriptor_result.map_err(|error| {
                    linux_writer_io_diagnostic("fd_inventory_entry", &process.join("fd"), &error);
                    CloseWriterGap::Unavailable
                })?;
                writer_scan_check(deadline)?;
                let candidate_result = std::fs::read_link(descriptor.path());
                writer_scan_check(deadline)?;
                let candidate = candidate_result.map_err(|error| {
                    linux_writer_io_diagnostic("fd_read_link", &descriptor.path(), &error);
                    CloseWriterGap::DescriptorChanged
                })?;
                if !path_is_within(&candidate, canonical) {
                    return Ok(None);
                }
                writer_scan_check(deadline)?;
                let metadata_result = std::fs::metadata(descriptor.path());
                writer_scan_check(deadline)?;
                let metadata = metadata_result.map_err(|error| {
                    linux_writer_io_diagnostic("fd_metadata", &descriptor.path(), &error);
                    CloseWriterGap::DescriptorChanged
                })?;
                let info_path = process.join("fdinfo").join(descriptor.file_name());
                writer_scan_check(deadline)?;
                let info_result = read_info(&info_path);
                writer_scan_check(deadline)?;
                let info = info_result.map_err(|error| {
                    linux_writer_io_diagnostic("fdinfo_read", &info_path, &error);
                    CloseWriterGap::DescriptorChanged
                })?;
                let access = linux_fd_access(&info).inspect_err(|reason| {
                    tracing::debug!(
                        operation = "fdinfo_access_parse",
                        path = %info_path.display(),
                        ?reason
                    );
                })?;
                revalidate_linux_descriptor_until(
                    &descriptor,
                    &candidate,
                    &metadata,
                    access,
                    &info_path,
                    deadline,
                    &mut read_info,
                )?;
                if let Some(authority) =
                    descriptor_authority(metadata.is_dir(), metadata.is_file(), access)
                {
                    return Ok(Some((candidate, authority)));
                }
                if !metadata.is_file() {
                    tracing::debug!(operation = "fd_type_unsupported", path = %descriptor.path().display());
                    return Err(CloseWriterGap::Unsupported.into());
                }
                Ok(None)
            })
        },
    )
}

#[cfg(target_os = "linux")]
fn revalidate_linux_descriptor_until(
    descriptor: &std::fs::DirEntry,
    candidate: &Path,
    metadata: &std::fs::Metadata,
    access: CloseDescriptorAccess,
    info_path: &Path,
    deadline: std::time::Instant,
    read_info: &mut impl FnMut(&Path) -> std::io::Result<String>,
) -> Result<(), WriterScanError> {
    use std::os::unix::fs::MetadataExt as _;

    writer_scan_check(deadline)?;
    let repeated_result = std::fs::metadata(descriptor.path());
    writer_scan_check(deadline)?;
    let repeated = repeated_result.map_err(|error| {
        linux_writer_io_diagnostic("fd_metadata_repeat", &descriptor.path(), &error);
        CloseWriterGap::DescriptorChanged
    })?;
    writer_scan_check(deadline)?;
    let repeated_link = std::fs::read_link(descriptor.path());
    writer_scan_check(deadline)?;
    let repeated_info = read_info(info_path);
    writer_scan_check(deadline)?;
    let repeated_info = repeated_info.map_err(|error| {
        linux_writer_io_diagnostic("fdinfo_read_repeat", info_path, &error);
        CloseWriterGap::DescriptorChanged
    })?;
    if let Err(error) = &repeated_link {
        linux_writer_io_diagnostic("fd_read_link_repeat", &descriptor.path(), error);
    }
    if (metadata.dev(), metadata.ino()) != (repeated.dev(), repeated.ino())
        || repeated_link.ok().as_deref() != Some(candidate)
        || linux_fd_access(&repeated_info).inspect_err(|reason| {
            tracing::debug!(
                operation = "fdinfo_access_parse_repeat",
                path = %info_path.display(),
                ?reason
            );
        })? != access
    {
        tracing::debug!(operation = "fd_revalidation", path = %descriptor.path().display());
        return Err(CloseWriterGap::DescriptorChanged.into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn descriptor_inventory_may_be_truncated(returned_bytes: usize, capacity_bytes: usize) -> bool {
    returned_bytes >= capacity_bytes
}

#[cfg(target_os = "macos")]
fn mac_descriptor_authority(
    mode: u16,
    open_flags: u32,
) -> Result<Option<CloseWriterAuthority>, CloseWriterGap> {
    // proc_fileinfo.fi_openflags uses kernel FREAD/FWRITE, not user O_ACCMODE.
    let access = match open_flags & 3 {
        1 => CloseDescriptorAccess::ReadOnly,
        2 => CloseDescriptorAccess::WriteOnly,
        3 => CloseDescriptorAccess::ReadWrite,
        _ => return Err(CloseWriterGap::Unsupported),
    };
    Ok(descriptor_authority(
        mode & 0o170_000 == 0o040_000,
        mode & 0o170_000 == 0o100_000,
        access,
    ))
}

#[cfg(target_os = "macos")]
fn mac_mapping_is_writer(protection: u32, share_mode: u32) -> bool {
    protection & 2 != 0 && matches!(share_mode, 4 | 5 | 7)
}

#[cfg(target_os = "macos")]
fn macos_selected_process_uid(
    observed_uid: libc::uid_t,
    effective_uid: libc::uid_t,
) -> Result<(), CloseWriterGap> {
    if observed_uid == effective_uid {
        Ok(())
    } else {
        Err(CloseWriterGap::ProcessChanged)
    }
}

#[cfg(target_os = "macos")]
fn mac_writer_process_until(
    pid: libc::pid_t,
    effective_uid: libc::uid_t,
    deadline: std::time::Instant,
) -> Result<CloseWriterProcess, WriterScanError> {
    use std::mem::{size_of, MaybeUninit};
    use std::os::unix::ffi::OsStrExt as _;
    writer_scan_check(deadline)?;
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    // SAFETY: output buffer matches PROC_PIDTBSDINFO and is valid for the call.
    let bytes = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            i32::try_from(size_of::<libc::proc_bsdinfo>()).expect("bsd info fits i32"),
        )
    };
    writer_scan_check(deadline)?;
    if usize::try_from(bytes).ok() != Some(size_of::<libc::proc_bsdinfo>()) {
        return Err(CloseWriterGap::Unavailable.into());
    }
    // SAFETY: the complete structure was initialized above.
    let info = unsafe { info.assume_init() };
    macos_selected_process_uid(info.pbi_uid, effective_uid)?;
    let mut executable = [0_u8; 4096];
    writer_scan_check(deadline)?;
    // SAFETY: executable is a writable buffer with the declared length.
    let bytes = unsafe { libc::proc_pidpath(pid, executable.as_mut_ptr().cast(), 4096) };
    writer_scan_check(deadline)?;
    if bytes <= 0 {
        return Err(CloseWriterGap::Unavailable.into());
    }
    let end = executable
        .iter()
        .position(|byte| *byte == 0)
        .ok_or(CloseWriterGap::Malformed)?;
    if end == 0 {
        return Err(CloseWriterGap::Malformed.into());
    }
    writer_scan_check(deadline)?;
    Ok(CloseWriterProcess {
        pid: u32::try_from(pid).map_err(|_| CloseWriterGap::Malformed)?,
        incarnation: OpaqueIdentity::parse(format!(
            "{}:{}",
            info.pbi_start_tvsec, info.pbi_start_tvusec
        ))
        .map_err(|_| CloseWriterGap::Malformed)?,
        executable: PathBuf::from(std::ffi::OsStr::from_bytes(&executable[..end])),
    })
}

#[cfg(target_os = "macos")]
fn stable_writer_observation(
    detector: CloseWriterDetector,
    before: CloseWriterProcess,
    observed: Option<(PathBuf, CloseWriterAuthority)>,
    after: Result<Option<CloseWriterProcess>, CloseWriterGap>,
) -> ExternalWriterEvidence {
    if after.ok().flatten().as_ref() != Some(&before) {
        return writer_gap(detector, Some(before.pid), CloseWriterGap::ProcessChanged);
    }
    match observed {
        Some((matched_path, authority)) => {
            ExternalWriterEvidence::Observed(CloseWriterObservation::Authority {
                detector,
                process: before,
                matched_path,
                authority,
            })
        }
        None => ExternalWriterEvidence::NoPositiveEvidence,
    }
}

#[cfg(target_os = "macos")]
fn mac_writer_scan_until(
    path: &Path,
    detector: CloseWriterDetector,
    deadline: std::time::Instant,
    mut inspect: impl FnMut(
        libc::pid_t,
        &Path,
    ) -> Result<Option<(PathBuf, CloseWriterAuthority)>, WriterScanError>,
) -> Result<ExternalWriterEvidence, String> {
    check_directory_deletion_deadline(Some(deadline))?;
    let canonical_result = path.canonicalize();
    check_directory_deletion_deadline(Some(deadline))?;
    let canonical =
        canonical_result.map_err(|error| format!("cannot bind Close writer target: {error}"))?;
    let effective_uid = unsafe { libc::geteuid() };
    let pids_result = macos_uid_pids_until(effective_uid, deadline);
    check_directory_deletion_deadline(Some(deadline))?;
    let pids = match pids_result {
        Ok(pids) => pids,
        Err(WriterScanError::Stopped(s)) => return Err(s),
        Err(WriterScanError::Gap(reason)) => return Ok(writer_gap(detector, None, reason)),
    };
    let mut incomplete = ExternalWriterEvidence::NoPositiveEvidence;
    for pid in pids.into_iter().filter(|pid| *pid > 0) {
        check_directory_deletion_deadline(Some(deadline))?;
        let before_result = mac_writer_process_until(pid, effective_uid, deadline);
        check_directory_deletion_deadline(Some(deadline))?;
        let before = match before_result {
            Ok(identity) => identity,
            Err(WriterScanError::Stopped(message)) => return Err(message),
            Err(WriterScanError::Gap(gap)) => {
                incomplete.remember_gap(writer_gap(detector, u32::try_from(pid).ok(), gap));
                continue;
            }
        };
        let observed_result = inspect(pid, &canonical);
        check_directory_deletion_deadline(Some(deadline))?;
        let observed = match observed_result {
            Ok(v) => v,
            Err(WriterScanError::Stopped(s)) => return Err(s),
            Err(WriterScanError::Gap(g)) => {
                incomplete.remember_gap(writer_gap(detector, Some(before.pid), g));
                continue;
            }
        };
        let after_result = mac_writer_process_until(pid, effective_uid, deadline);
        check_directory_deletion_deadline(Some(deadline))?;
        let after = match after_result {
            Ok(identity) => Ok(Some(identity)),
            Err(WriterScanError::Gap(gap)) => Err(gap),
            Err(WriterScanError::Stopped(message)) => return Err(message),
        };
        let evidence = stable_writer_observation(detector, before, observed, after);
        if evidence.is_positive() {
            check_directory_deletion_deadline(Some(deadline))?;
            return Ok(evidence);
        }
        incomplete.remember_gap(evidence);
    }
    check_directory_deletion_deadline(Some(deadline))?;
    Ok(incomplete)
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct MacProcFileInfo {
    open_flags: u32,
    status: u32,
    offset: i64,
    file_type: i32,
    guard_flags: u32,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct MacVnodeFdInfoWithPath {
    file: MacProcFileInfo,
    vnode: libc::vnode_info_path,
}

#[cfg(target_os = "macos")]
fn mac_vnode_fd_info(
    pid: libc::pid_t,
    fd: i32,
    recheck: bool,
) -> Result<MacVnodeFdInfoWithPath, CloseWriterGap> {
    use std::mem::{size_of, MaybeUninit};

    const PROC_PIDFDVNODEPATHINFO: i32 = 2;
    let mut output = MaybeUninit::<MacVnodeFdInfoWithPath>::zeroed();
    let length = i32::try_from(size_of::<MacVnodeFdInfoWithPath>()).expect("vnode info fits i32");
    // SAFETY: output is valid writable storage of the requested C structure size.
    let bytes = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            PROC_PIDFDVNODEPATHINFO,
            output.as_mut_ptr().cast(),
            length,
        )
    };
    // libproc returns zero on syscall failure and leaves errno from that call.
    if bytes == 0 {
        let errno = std::io::Error::last_os_error().raw_os_error();
        tracing::warn!(
            pid,
            fd,
            recheck,
            ?errno,
            "Close macOS vnode FD read unavailable"
        );
        return Err(CloseWriterGap::Unavailable);
    }
    if bytes != length {
        tracing::warn!(
            pid,
            fd,
            recheck,
            bytes,
            expected_bytes = length,
            "Close macOS vnode FD read malformed"
        );
        return Err(CloseWriterGap::Malformed);
    }
    // SAFETY: the complete structure was initialized by the successful call.
    Ok(unsafe { output.assume_init() })
}

#[cfg(target_os = "macos")]
fn mac_vnode_descriptors_until(
    pid: libc::pid_t,
    deadline: std::time::Instant,
) -> Result<Vec<libc::proc_fdinfo>, WriterScanError> {
    use std::mem::size_of;

    let mut descriptor_capacity = 256_usize;
    loop {
        writer_scan_check(deadline)?;
        let mut descriptors = vec![
            libc::proc_fdinfo {
                proc_fd: 0,
                proc_fdtype: 0
            };
            descriptor_capacity
        ];
        let capacity_bytes = descriptors.len() * size_of::<libc::proc_fdinfo>();
        let capacity_bytes_i32 = i32::try_from(capacity_bytes)
            .map_err(|_| WriterScanError::Gap(CloseWriterGap::Unavailable))?;
        writer_scan_check(deadline)?;
        // SAFETY: the vector provides writable storage for exactly the byte count passed.
        let descriptor_bytes = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                descriptors.as_mut_ptr().cast(),
                capacity_bytes_i32,
            )
        };
        writer_scan_check(deadline)?;
        if descriptor_bytes <= 0 {
            return Err(WriterScanError::Gap(CloseWriterGap::Unavailable));
        }
        let descriptor_bytes =
            usize::try_from(descriptor_bytes).expect("positive descriptor byte count");
        if descriptor_bytes % size_of::<libc::proc_fdinfo>() != 0 {
            return Err(WriterScanError::Gap(CloseWriterGap::Malformed));
        }
        if !descriptor_inventory_may_be_truncated(descriptor_bytes, capacity_bytes) {
            descriptors.truncate(descriptor_bytes / size_of::<libc::proc_fdinfo>());
            let mut vnode_descriptors = Vec::new();
            for descriptor in descriptors {
                writer_scan_check(deadline)?;
                if descriptor.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32 {
                    vnode_descriptors.push(descriptor);
                }
            }
            writer_scan_check(deadline)?;
            return Ok(vnode_descriptors);
        }
        descriptor_capacity = descriptor_capacity
            .checked_mul(2)
            .filter(|capacity| *capacity <= 1_048_576)
            .ok_or(WriterScanError::Gap(CloseWriterGap::Unavailable))?;
    }
}

#[cfg(target_os = "macos")]
fn mac_inspect_open_descriptors_until(
    pid: libc::pid_t,
    canonical: &Path,
    deadline: std::time::Instant,
) -> Result<Option<(PathBuf, CloseWriterAuthority)>, WriterScanError> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt as _;

    let descriptors = mac_vnode_descriptors_until(pid, deadline)?;
    scan_writer_entries(descriptors, deadline, |descriptor| {
        writer_scan_check(deadline)?;
        let info_result = mac_vnode_fd_info(pid, descriptor.proc_fd, false);
        writer_scan_check(deadline)?;
        let info = info_result.map_err(WriterScanError::from)?;
        let path_bytes = info.vnode.vip_path.as_flattened();
        // SAFETY: path_bytes points to the initialized kernel path buffer; bounded below.
        let path_bytes = unsafe {
            std::slice::from_raw_parts(path_bytes.as_ptr().cast::<u8>(), path_bytes.len())
        };
        let candidate =
            CStr::from_bytes_until_nul(path_bytes).map_err(|_| CloseWriterGap::Malformed)?;
        let candidate = PathBuf::from(std::ffi::OsStr::from_bytes(candidate.to_bytes()));
        if !path_is_within(&candidate, canonical) {
            writer_scan_check(deadline)?;
            return Ok(None);
        }
        writer_scan_check(deadline)?;
        let repeated_result = mac_vnode_fd_info(pid, descriptor.proc_fd, true);
        writer_scan_check(deadline)?;
        let repeated = repeated_result.map_err(WriterScanError::from)?;
        let stat = info.vnode.vip_vi.vi_stat;
        let repeated_stat = repeated.vnode.vip_vi.vi_stat;
        let flags_changed = info.file.open_flags != repeated.file.open_flags;
        let device_changed = stat.vst_dev != repeated_stat.vst_dev;
        let inode_changed = stat.vst_ino != repeated_stat.vst_ino;
        let mode_changed = stat.vst_mode != repeated_stat.vst_mode;
        let path_buffer_changed = info.vnode.vip_path != repeated.vnode.vip_path;
        if flags_changed || device_changed || inode_changed || mode_changed || path_buffer_changed {
            writer_scan_check(deadline)?;
            tracing::warn!(
                pid,
                fd = descriptor.proc_fd,
                flags_changed,
                device_changed,
                inode_changed,
                mode_changed,
                path_buffer_changed,
                "Close macOS vnode FD samples differ"
            );
            return Err(WriterScanError::Gap(CloseWriterGap::DescriptorChanged));
        }
        if let Some(authority) = mac_descriptor_authority(stat.vst_mode, info.file.open_flags)
            .map_err(WriterScanError::from)?
        {
            writer_scan_check(deadline)?;
            return Ok(Some((candidate, authority)));
        }
        Ok(None)
    })
}

#[cfg(target_os = "macos")]
fn quarantine_has_open_descriptors_mac_until(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    quarantine_has_open_descriptors_mac_until_scoped(path, deadline)
}

#[cfg(target_os = "macos")]
fn quarantine_has_open_descriptors_mac_until_scoped(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    mac_writer_scan_until(
        path,
        CloseWriterDetector::Descriptor,
        deadline,
        |pid, canonical| mac_inspect_open_descriptors_until(pid, canonical, deadline),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn quarantine_has_open_descriptors(_path: &Path) -> Result<ExternalWriterEvidence, String> {
    Err("open-descriptor inspection is unsupported on this platform".to_string())
}

#[cfg(target_os = "linux")]
fn quarantine_has_open_descriptors_until(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    check_directory_deletion_deadline(Some(deadline))?;
    let result = quarantine_has_open_descriptors_with_info_reader_until_scoped(
        path,
        Path::new("/proc"),
        deadline,
        |path| std::fs::read_to_string(path),
    );
    check_directory_deletion_deadline(Some(deadline))?;
    result
}

#[cfg(target_os = "macos")]
fn quarantine_has_open_descriptors_until(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    check_directory_deletion_deadline(Some(deadline))?;
    quarantine_has_open_descriptors_mac_until(path, deadline)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn quarantine_has_open_descriptors_until(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    check_directory_deletion_deadline(Some(deadline))?;
    let result = quarantine_has_open_descriptors(path);
    check_directory_deletion_deadline(Some(deadline))?;
    result
}

fn quarantine_has_process_cwd_until(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    check_directory_deletion_deadline(Some(deadline))?;
    #[cfg(target_os = "linux")]
    let result = {
        let uid = unsafe { libc::geteuid() };
        quarantine_has_process_cwd_in_until(path, Path::new("/proc"), uid, deadline)
    };
    #[cfg(target_os = "macos")]
    let result = quarantine_has_process_cwd_mac_until(path, deadline);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result = quarantine_has_process_cwd(path);
    check_directory_deletion_deadline(Some(deadline))?;
    result
}

fn quarantine_has_writable_mappings_until(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<ExternalWriterEvidence, String> {
    check_directory_deletion_deadline(Some(deadline))?;
    #[cfg(target_os = "linux")]
    let result = {
        let uid = unsafe { libc::geteuid() };
        quarantine_has_writable_mappings_in_until(path, Path::new("/proc"), uid, deadline)
    };
    #[cfg(target_os = "macos")]
    let result = quarantine_has_writable_mappings_mac_until(path, deadline);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result = quarantine_has_writable_mappings(path);
    check_directory_deletion_deadline(Some(deadline))?;
    result
}
#[cfg(test)]
mod tests {
    fn opaque_identity(value: &str) -> OpaqueIdentity {
        OpaqueIdentity::parse(value).expect("test stable identity is non-empty")
    }



    use phoenix_core::domain::close::{
        CloseLossItem, GitPathIdentity, OpaqueIdentity, WorktreeFingerprint, WorktreeId,
        WorktreeIdentity,
    };

    use std::path::{Path, PathBuf};




    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ProcessStepCall {
        Bash,
        Tmux,
        Terminal,
        Browser,
    }


    fn opaque_ids(ids: &[String]) -> Vec<super::OpaqueIdentity> {
        ids.iter()
            .map(|id| super::OpaqueIdentity::parse(id.clone()).unwrap())
            .collect()
    }


























    #[cfg(target_os = "macos")]
    #[test]
    fn macos_disposable_writer_scan_finds_same_user_process_cwd() {
        use std::process::Command;
        use std::time::{Duration, Instant};

        let target = tempfile::tempdir().unwrap();
        let mut writer = Command::new("/bin/sleep")
            .arg("30")
            .current_dir(target.path())
            .spawn()
            .unwrap();
        let evidence = super::quarantine_has_process_cwd_mac_until(
            target.path(),
            Instant::now() + Duration::from_secs(10),
        );
        let _ = writer.kill();
        let _ = writer.wait();
        assert!(
            matches!(
                &evidence,
                Ok(super::ExternalWriterEvidence::Observed(
                    super::CloseWriterObservation::Authority {
                        authority: super::CloseWriterAuthority::WorkingDirectory,
                        process,
                        ..
                    }
                )) if process.pid == writer.id()
            ),
            "same-user process cwd should block retirement: {evidence:?}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn full_descriptor_buffer_requires_larger_inventory() {
        assert!(super::descriptor_inventory_may_be_truncated(4096, 4096));
        assert!(super::descriptor_inventory_may_be_truncated(8192, 4096));
        assert!(!super::descriptor_inventory_may_be_truncated(4080, 4096));
    }

    #[test]
    fn selected_macos_pid_with_changed_uid_fails_closed_as_process_changed() {
        assert_eq!(super::macos_selected_process_uid(501, 501), Ok(()));
        assert_eq!(
            super::macos_selected_process_uid(502, 501),
            Err(super::CloseWriterGap::ProcessChanged)
        );
    }

    #[test]
    fn expired_macos_process_inventory_stops_before_listing() {
        let listed = std::cell::Cell::new(false);
        let result = super::macos_uid_pids_with_until(
            501,
            |_, _, _, _| {
                listed.set(true);
                0
            },
            std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(1))
                .unwrap(),
        );
        assert!(matches!(result, Err(super::WriterScanError::Stopped(_))));
        assert!(!listed.get());
    }

    fn run_git(repository: &Path, arguments: &[&str]) {
        let output = phoenix_core::git::command()
            .args(arguments)
            .current_dir(repository)
            .env("GIT_AUTHOR_NAME", "Close Test")
            .env("GIT_AUTHOR_EMAIL", "close@example.invalid")
            .env("GIT_COMMITTER_NAME", "Close Test")
            .env("GIT_COMMITTER_EMAIL", "close@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn run_git_output(repository: &Path, arguments: &[&str]) -> String {
        let output = phoenix_core::git::command()
            .args(arguments)
            .current_dir(repository)
            .env("GIT_AUTHOR_NAME", "Close Test")
            .env("GIT_AUTHOR_EMAIL", "close@example.invalid")
            .env("GIT_COMMITTER_NAME", "Close Test")
            .env("GIT_COMMITTER_EMAIL", "close@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn inspection_identity(path: &Path) -> WorktreeIdentity {
        #[cfg(unix)]
        let locator = {
            use std::os::unix::ffi::OsStrExt as _;
            GitPathIdentity::from_bytes(path.as_os_str().as_bytes().to_vec())
        };
        #[cfg(not(unix))]
        let locator = GitPathIdentity::from_bytes(path.to_string_lossy().as_bytes().to_vec());
        WorktreeIdentity::from_parts(
            WorktreeId::parse("inspection-test-worktree").unwrap(),
            WorktreeFingerprint::parse(
                phoenix_core::git::observe_worktree_fingerprint(path).unwrap(),
            )
            .unwrap(),
            locator,
        )
    }

    fn initialize_repository(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        run_git(path, &["init", "--quiet"]);
        std::fs::write(path.join("tracked"), "initial\n").unwrap();
        run_git(path, &["add", "tracked"]);
        run_git(path, &["commit", "--quiet", "-m", "initial"]);
    }

    #[cfg(unix)]
    fn open_directory(path: &Path) -> std::os::fd::OwnedFd {
        std::fs::File::open(path).unwrap().into()
    }

    #[cfg(unix)]
    fn preserved_private_slot(root: &Path) -> std::path::PathBuf {
        std::fs::read_dir(root)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name().is_some_and(|name| {
                    name.as_encoded_bytes()
                        .starts_with(b".phoenix-delete-entry-")
                })
            })
            .expect("replacement must remain in an identity-bound private slot")
    }

    #[cfg(unix)]
    #[derive(Default)]
    struct RecordingWorktreeMutationExecutor {
        attempts: usize,
        executed: usize,
        refuse_at: Option<usize>,
        in_effect: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }


    // Synthetic admission wait: mutate a name AFTER the caller has prepared
    // its owned effect and BEFORE invoking that effect. No DB/native fixture.
    #[cfg(unix)]
    struct BoundaryReplacingExecutor {
        attempts: usize,
        before_effect: Box<dyn FnMut(usize)>,
    }


    #[cfg(unix)]
    struct BoundaryDeletionDriver(BoundaryReplacingExecutor);



    #[cfg(unix)]
    fn linked_close_worktree(temp: &tempfile::TempDir) -> std::path::PathBuf {
        let repository = temp.path().join("repository");
        initialize_repository(&repository);
        let target = temp.path().join("linked");
        run_git(
            &repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "close-target",
                target.to_str().unwrap(),
            ],
        );
        target
    }


    #[cfg(unix)]
    fn synthetic_inspection_output(stdout: Vec<u8>, success: bool) -> std::process::Output {
        synthetic_inspection_output_raw(stdout, Vec::new(), if success { 0 } else { 1 << 8 })
    }

    #[cfg(unix)]
    fn synthetic_inspection_output_raw(
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        raw_status: i32,
    ) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt as _;
        std::process::Output {
            status: std::process::ExitStatus::from_raw(raw_status),
            stdout,
            stderr,
        }
    }

    #[cfg(unix)]
    fn synthetic_inspection_succeeds(command: &std::process::Command, operation: &str) -> bool {
        operation != "Git ref backend inspection"
            && !command.get_args().any(|argument| argument == "show-ref")
    }

    #[cfg(unix)]
    fn assert_unsupported_inspection_is_read_only(command: &std::process::Command, stopped: bool) {
        assert!(!stopped, "inspection continued after unsupported state");
        assert!(!command
            .get_envs()
            .any(|(key, value)| key == "GIT_INDEX_FILE" && value.is_some()));
        assert!(!command.get_args().any(|arg| arg == "update-index"));
    }

    #[cfg(unix)]
    fn assert_synthetic_index_unchanged(repository: &Path) {
        assert_eq!(
            std::fs::read(repository.join(".git/index")).unwrap(),
            b"synthetic-index"
        );
        assert_eq!(
            std::fs::read_dir(repository.join(".git")).unwrap().count(),
            2
        );
    }












    #[cfg(unix)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum UnbornHeadScenario {
        GenuineUnborn,
        FatalHead,
        SignaledHead,
        DiagnosticMissingHead,
        DiagnosticAbsentRef,
        DanglingBranchRef,
        ReboundSymbolicHead,
        NewlyResolvedHead,
    }

    #[cfg(unix)]
    #[derive(Default)]
    struct HeadReadCounts {
        symbolic: usize,
        head: usize,
    }

    #[cfg(unix)]
    fn synthetic_head_inspection_output(
        command: &std::process::Command,
        deadline: std::time::Instant,
        operation: &str,
        scenario: UnbornHeadScenario,
        reads: &mut HeadReadCounts,
    ) -> std::process::Output {
        assert!(deadline > std::time::Instant::now());
        assert_eq!(operation, "test HEAD inspection");
        let args = command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let subcommand = args.iter().map(String::as_str).find(|argument| {
            matches!(
                *argument,
                "symbolic-ref" | "rev-parse" | "check-ref-format" | "show-ref"
            )
        });
        match subcommand {
            Some("symbolic-ref") => {
                reads.symbolic += 1;
                let branch =
                    if scenario == UnbornHeadScenario::ReboundSymbolicHead && reads.symbolic > 1 {
                        b"refs/heads/other\n".to_vec()
                    } else {
                        b"refs/heads/main\n".to_vec()
                    };
                synthetic_inspection_output(branch, true)
            }
            Some("rev-parse") => {
                reads.head += 1;
                match scenario {
                    UnbornHeadScenario::FatalHead if reads.head == 1 => {
                        synthetic_inspection_output_raw(
                            Vec::new(),
                            b"fatal: broken repository\n".to_vec(),
                            128 << 8,
                        )
                    }
                    UnbornHeadScenario::SignaledHead if reads.head == 1 => {
                        synthetic_inspection_output_raw(Vec::new(), Vec::new(), 9)
                    }
                    UnbornHeadScenario::DiagnosticMissingHead if reads.head == 1 => {
                        synthetic_inspection_output_raw(
                            Vec::new(),
                            b"warning: uncertain\n".to_vec(),
                            1 << 8,
                        )
                    }
                    UnbornHeadScenario::NewlyResolvedHead if reads.head > 1 => {
                        synthetic_inspection_output_raw(
                            b"1111111111111111111111111111111111111111\n".to_vec(),
                            Vec::new(),
                            0,
                        )
                    }
                    _ => synthetic_inspection_output_raw(Vec::new(), Vec::new(), 1 << 8),
                }
            }
            Some("check-ref-format") => synthetic_inspection_output(Vec::new(), true),
            Some("show-ref") => {
                assert!(deadline > std::time::Instant::now());
                assert!(command.get_envs().any(|(name, value)| {
                    name == "LC_ALL" && value == Some(std::ffi::OsStr::new("C"))
                }));
                match scenario {
                    UnbornHeadScenario::DanglingBranchRef => {
                        synthetic_inspection_output_raw(Vec::new(), Vec::new(), 0)
                    }
                    UnbornHeadScenario::DiagnosticAbsentRef => synthetic_inspection_output_raw(
                        Vec::new(),
                        b"error: reference does not exist\nwarning: incomplete ref lookup\n"
                            .to_vec(),
                        2 << 8,
                    ),
                    _ => synthetic_inspection_output_raw(
                        Vec::new(),
                        b"error: reference does not exist\n".to_vec(),
                        2 << 8,
                    ),
                }
            }
            _ => panic!("unexpected HEAD inspection command: {args:?}"),
        }
    }


    #[cfg(target_os = "linux")]
    #[test]
    fn linux_status_parser_returns_only_the_effective_uid() {
        assert_eq!(
            super::LinuxProcessEffectiveUid::parse_status(
                "Name:\ttest\nUid:\t1000\t1001\t1002\t1003\nGid:\t2000\t2001\t2002\t2003\n",
            ),
            Ok(super::LinuxProcessEffectiveUid(1001))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_status_parser_rejects_missing_malformed_and_ambiguous_credentials() {
        for status in [
            "Name:\ttest\n",
            "Uid:\t1000\t1000\t1000\n",
            "Uid:\t1000\t1000\t1000\t1000\t1000\n",
            "Uid:\t1000\tnot-a-uid\t1000\t1000\n",
            "Uid:\t1000\t1000\t1000\t1000\nUid:\t2000\t2000\t2000\t2000\n",
        ] {
            assert!(
                super::LinuxProcessEffectiveUid::parse_status(status).is_err(),
                "accepted ambiguous status: {status:?}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_vnode_fd_read_unavailable_is_not_a_changed_sample() {
        use std::os::fd::AsRawFd as _;

        let file = tempfile::NamedTempFile::new().unwrap();
        let pid = i32::try_from(std::process::id()).unwrap();
        assert!(super::mac_vnode_fd_info(pid, file.as_file().as_raw_fd(), false).is_ok());
        assert!(matches!(
            super::mac_vnode_fd_info(pid, -1, false),
            Err(super::CloseWriterGap::Unavailable)
        ));
        assert!(matches!(
            super::mac_vnode_fd_info(pid, -1, true),
            Err(super::CloseWriterGap::Unavailable)
        ));
    }

    #[test]
    fn mac_descriptor_flags_distinguish_readers_and_namespace_authority() {
        use super::{
            CloseDescriptorAccess as Access, CloseFileWriteAccess as Write,
            CloseWriterAuthority as Authority,
        };
        assert_eq!(super::mac_descriptor_authority(0o100_644, 1), Ok(None));
        assert_eq!(
            super::mac_descriptor_authority(0o100_644, 2),
            Ok(Some(Authority::WritableFile(Write::WriteOnly)))
        );
        assert_eq!(
            super::mac_descriptor_authority(0o100_644, 3),
            Ok(Some(Authority::WritableFile(Write::ReadWrite)))
        );
        assert_eq!(
            super::mac_descriptor_authority(0o040_755, 1),
            Ok(Some(Authority::DirectoryDescriptor(Access::ReadOnly)))
        );
        assert!(super::mac_descriptor_authority(0o100_644, 0).is_err());
        for share_mode in 0..10 {
            assert!(!super::mac_mapping_is_writer(1, share_mode));
            assert_eq!(
                super::mac_mapping_is_writer(3, share_mode),
                matches!(share_mode, 4 | 5 | 7)
            );
        }
    }


    #[cfg(target_os = "linux")]
    #[test]
    fn linux_writer_process_expired_deadline_precedes_missing_or_malformed_identity() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["17", "not-a-pid"] {
            let result = super::linux_writer_process_until(
                &temp.path().join(name),
                "test-boot",
                std::time::Instant::now(),
            );
            assert!(matches!(result, Err(super::WriterScanError::Stopped(_))));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_process_owner_expired_deadline_precedes_missing_or_malformed_status() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("17");
        std::fs::create_dir(&path).unwrap();
        let process = std::fs::read_dir(temp.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        for status in [None, Some("malformed status")] {
            if let Some(status) = status {
                std::fs::write(path.join("status"), status).unwrap();
            }
            let result =
                super::linux_process_owner_until(&process, 1, "test", std::time::Instant::now());
            assert!(matches!(result, Err(super::WriterScanError::Stopped(_))));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_zombie_expired_deadline_precedes_missing_tasks_or_malformed_status() {
        let temp = tempfile::tempdir().unwrap();
        for status in [
            "malformed status",
            "State:\tZ (zombie)\nThreads:\t1\nUid:\t1\t1\t1\t1\n",
        ] {
            let result = super::linux_zombie_has_no_sibling_threads_until(
                &temp.path().join("17"),
                status,
                std::time::Instant::now(),
            );
            assert!(matches!(result, Err(super::WriterScanError::Stopped(_))));
        }
    }


    #[cfg(target_os = "linux")]
    fn fake_linux_process(proc_root: &Path, pid: u32, uid: u32, start: u64) -> PathBuf {
        let process = proc_root.join(pid.to_string());
        std::fs::create_dir_all(process.join("fd")).unwrap();
        std::fs::create_dir(process.join("fdinfo")).unwrap();
        std::fs::create_dir_all(proc_root.join("sys/kernel/random")).unwrap();
        std::fs::write(proc_root.join("sys/kernel/random/boot_id"), "test-boot").unwrap();
        std::fs::write(
            process.join("status"),
            format!("State:\tS (sleeping)\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
        )
        .unwrap();
        let mut fields = vec!["0".to_owned(); 20];
        fields[0] = "S".into();
        fields[19] = start.to_string();
        std::fs::write(
            process.join("stat"),
            format!("{pid} (fake process) {}\n", fields.join(" ")),
        )
        .unwrap();
        std::os::unix::fs::symlink("/test/executable", process.join("exe")).unwrap();
        std::os::unix::fs::symlink("/outside", process.join("cwd")).unwrap();
        std::fs::write(process.join("maps"), "").unwrap();
        process
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_writer_scan_propagates_detector_stop_without_gap_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&target).unwrap();
        fake_linux_process(&proc_root, 17, 1, 42);
        let inspected = std::cell::Cell::new(false);
        let result = super::linux_writer_scan_until(
            &target,
            &proc_root,
            1,
            super::CloseWriterDetector::LinuxMapping,
            std::time::Instant::now() + std::time::Duration::from_secs(30),
            |_, _| {
                inspected.set(true);
                Err(super::WriterScanError::Stopped("fixture stop".to_owned()))
            },
        );
        assert!(inspected.get());
        assert!(matches!(result, Err(message) if message == "fixture stop"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_writer_scan_keeps_searching_after_an_unavailable_process() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&target).unwrap();
        fake_linux_process(&proc_root, 17, 1, 42);
        fake_linux_process(&proc_root, 18, 1, 43);
        let mut visited = Vec::new();
        let evidence = super::linux_writer_scan(
            &target,
            &proc_root,
            1,
            super::CloseWriterDetector::LinuxCwd,
            |process, canonical| {
                visited.push(process.file_name().unwrap().to_owned());
                if visited.len() == 1 {
                    Err(super::CloseWriterGap::Unavailable)
                } else {
                    Ok(Some((
                        canonical.to_path_buf(),
                        super::CloseWriterAuthority::WorkingDirectory,
                    )))
                }
            },
        )
        .unwrap();
        assert_eq!(visited.len(), 2);
        assert!(matches!(
            evidence,
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::Authority {
                process,
                matched_path,
                ..
            }) if visited[1] == process.pid.to_string().as_str() && matched_path == target.canonicalize().unwrap()
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_writer_scan_missing_pre_owner_status_is_attributed_gap_for_each_detector() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&target).unwrap();
        let process = fake_linux_process(&proc_root, 17, 1, 42);
        std::fs::remove_file(process.join("status")).unwrap();

        for detector in [
            super::CloseWriterDetector::LinuxDescriptor,
            super::CloseWriterDetector::LinuxCwd,
            super::CloseWriterDetector::LinuxMapping,
        ] {
            let inspected = std::cell::Cell::new(false);
            let result = super::linux_writer_scan_until(
                &target,
                &proc_root,
                1,
                detector,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
                |_, _| {
                    inspected.set(true);
                    Ok(None)
                },
            )
            .unwrap();

            assert!(
                !inspected.get(),
                "inspected process with missing owner status"
            );
            assert!(matches!(
                result,
                super::ExternalWriterEvidence::Observed(
                    super::CloseWriterObservation::InspectionGap {
                        detector: observed_detector,
                        pid: Some(17),
                        reason: super::CloseWriterGap::Unavailable,
                        ..
                    }
                ) if observed_detector == detector
            ));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_zombie_classification_requires_unambiguous_kernel_state() {
        assert_eq!(
            super::linux_process_is_zombie("State:\tZ (zombie)\n"),
            Ok(true)
        );
        assert_eq!(
            super::linux_process_is_zombie("State:\tS (sleeping)\nName: zombie\n"),
            Ok(false)
        );
        for status in [
            "",
            "State:\n",
            "State: unknown\n",
            "State: ZZ\n",
            "State: Z\nState: S\n",
        ] {
            assert!(super::linux_process_is_zombie(status).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_zombie_without_executable_does_not_hide_writers_or_live_gaps() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        let zombie = fake_linux_process(&proc_root, 3, 1, 42);
        std::fs::write(
            zombie.join("status"),
            "State:\tZ (zombie)\nThreads:\t1\nUid:\t1\t1\t1\t1\n",
        )
        .unwrap();
        std::fs::create_dir_all(zombie.join("task/3")).unwrap();
        let stat = std::fs::read_to_string(zombie.join("stat")).unwrap();
        std::fs::write(zombie.join("stat"), stat.replace(") S ", ") Z ")).unwrap();
        for name in ["exe", "cwd", "maps"] {
            std::fs::remove_file(zombie.join(name)).unwrap();
        }
        for detector in [
            super::CloseWriterDetector::LinuxDescriptor,
            super::CloseWriterDetector::LinuxCwd,
            super::CloseWriterDetector::LinuxMapping,
        ] {
            let scan = || {
                super::linux_writer_scan(&quarantine, &proc_root, 1, detector, |_, _| {
                    Ok(Some((
                        quarantine.clone(),
                        super::CloseWriterAuthority::WorkingDirectory,
                    )))
                })
                .unwrap()
            };
            assert!(matches!(
                scan(),
                super::ExternalWriterEvidence::NoPositiveEvidence
            ));
            let live = fake_linux_process(&proc_root, 4, 1, 43);
            assert!(
                matches!(scan(), super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::Authority { process, .. }) if process.pid == 4)
            );
            std::fs::remove_file(live.join("exe")).unwrap();
            assert!(matches!(
                scan(),
                super::ExternalWriterEvidence::Observed(
                    super::CloseWriterObservation::InspectionGap { pid: Some(4), .. }
                )
            ));
            std::fs::remove_dir_all(live).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_zombie_leader_with_sibling_threads_remains_a_gap() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        let leader = fake_linux_process(&proc_root, 3, 1, 42);
        std::fs::create_dir_all(leader.join("task/3")).unwrap();
        std::fs::create_dir(leader.join("task/4")).unwrap();
        std::fs::remove_file(leader.join("exe")).unwrap();
        for threads in ["2", "1", "unknown"] {
            std::fs::write(
                leader.join("status"),
                format!("State:\tZ (zombie)\nThreads:\t{threads}\nUid:\t1\t1\t1\t1\n"),
            )
            .unwrap();
            let evidence = super::linux_writer_scan(
                &quarantine,
                &proc_root,
                1,
                super::CloseWriterDetector::LinuxCwd,
                |_, _| Ok(None),
            )
            .unwrap();
            assert!(matches!(
                evidence,
                super::ExternalWriterEvidence::Observed(
                    super::CloseWriterObservation::InspectionGap { pid: Some(3), .. }
                )
            ));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_live_to_zombie_during_observation_is_a_gap() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        let process = fake_linux_process(&proc_root, 3, 1, 42);
        let evidence = super::linux_writer_scan(
            &quarantine,
            &proc_root,
            1,
            super::CloseWriterDetector::LinuxCwd,
            |_, _| {
                std::fs::write(
                    process.join("status"),
                    "State:\tZ (zombie)\nThreads:\t1\nUid:\t1\t1\t1\t1\n",
                )
                .unwrap();
                Ok(None)
            },
        )
        .unwrap();
        assert!(matches!(
            evidence,
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::InspectionGap {
                reason: super::CloseWriterGap::ProcessChanged,
                ..
            })
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_descriptor_scan_classifies_access_and_retains_identity() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        let file = quarantine.join("open-file");
        std::fs::write(&file, "data").unwrap();
        // SAFETY: geteuid has no preconditions and does not inspect processes.
        let uid = unsafe { libc::geteuid() };
        let process = fake_linux_process(&proc_root, 1274, uid, 44);
        std::os::unix::fs::symlink(&file, process.join("fd/3")).unwrap();
        std::fs::write(process.join("fdinfo/3"), "pos:\t0\nflags:\t0100000\n").unwrap();
        assert_eq!(
            super::quarantine_has_open_descriptors_in(&quarantine, &proc_root).unwrap(),
            super::ExternalWriterEvidence::NoPositiveEvidence
        );
        for (flags, expected) in [
            ("0100001", super::CloseFileWriteAccess::WriteOnly),
            ("0100002", super::CloseFileWriteAccess::ReadWrite),
        ] {
            std::fs::write(process.join("fdinfo/3"), format!("flags:\t{flags}\n")).unwrap();
            assert!(
                matches!(super::quarantine_has_open_descriptors_in(&quarantine, &proc_root).unwrap(),
                super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::Authority { detector: super::CloseWriterDetector::LinuxDescriptor, process, matched_path, authority: super::CloseWriterAuthority::WritableFile(access) })
                if process.pid == 1274 && process.incarnation.as_str() == "test-boot:44" && process.executable == Path::new("/test/executable") && matched_path == file && access == expected)
            );
        }
        std::fs::remove_file(process.join("fd/3")).unwrap();
        std::os::unix::fs::symlink(&quarantine, process.join("fd/3")).unwrap();
        std::fs::write(process.join("fdinfo/3"), "flags:\t0100000\n").unwrap();
        assert!(matches!(
            super::quarantine_has_open_descriptors_in(&quarantine, &proc_root).unwrap(),
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::Authority {
                authority: super::CloseWriterAuthority::DirectoryDescriptor(
                    super::CloseDescriptorAccess::ReadOnly
                ),
                ..
            })
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_descriptor_scan_exempts_only_the_exact_live_self_borrow() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let other = temp.path().join("other");
        std::fs::create_dir(&quarantine).unwrap();
        std::fs::create_dir(&other).unwrap();
        let witness = capture_linux_descriptor_test_slot(&quarantine, "quarantine");
        let borrow = witness.self_descriptor_borrow().unwrap();
        // SAFETY: geteuid and getpid have no preconditions.
        let uid = unsafe { libc::geteuid() };
        let pid = unsafe { libc::getpid() };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);

        let make_proc = |root: &Path, process_pid: u32, fd: i32, target: &Path| {
            fake_linux_readonly_descriptor(root, process_pid, uid, fd, target);
        };

        let ordinary_proc = temp.path().join("ordinary-proc");
        make_proc(&ordinary_proc, pid.cast_unsigned(), borrow.fd, &quarantine);
        assert_linux_unscoped_directory_authority(&quarantine, &ordinary_proc, deadline);

        let exact_proc = temp.path().join("exact-proc");
        make_proc(&exact_proc, pid.cast_unsigned(), borrow.fd, &quarantine);
        assert_linux_scoped_descriptor_repeatedly_exempt(
            &quarantine,
            &exact_proc,
            deadline,
            &borrow,
        );
        // An exempt slot must not stop inventory inspection before other authority.
        let mixed_process = exact_proc.join(pid.to_string());
        let extra_fd = borrow.fd + 100;
        std::os::unix::fs::symlink(&quarantine, mixed_process.join(format!("fd/{extra_fd}")))
            .unwrap();
        std::fs::write(
            mixed_process.join(format!("fdinfo/{extra_fd}")),
            "flags:\t0100000\n",
        )
        .unwrap();
        assert_linux_scoped_descriptor_authority(&quarantine, &exact_proc, deadline, &borrow);

        let duplicate_proc = temp.path().join("duplicate-proc");
        make_proc(
            &duplicate_proc,
            pid.cast_unsigned(),
            borrow.fd + 1,
            &quarantine,
        );
        assert_linux_scoped_descriptor_authority(&quarantine, &duplicate_proc, deadline, &borrow);

        let other_pid_proc = temp.path().join("other-pid-proc");
        make_proc(
            &other_pid_proc,
            pid.cast_unsigned() + 1,
            borrow.fd,
            &quarantine,
        );
        assert_linux_scoped_descriptor_authority(&quarantine, &other_pid_proc, deadline, &borrow);

        let other_witness = capture_linux_descriptor_test_slot(&other, "other");
        let other_borrow = other_witness.self_descriptor_borrow().unwrap();
        let mismatched_borrow = super::SelfDeletionDescriptorBorrow {
            witness: &other_witness,
            pid: borrow.pid,
            fd: borrow.fd,
            device: other_borrow.device,
            inode: other_borrow.inode,
            kind: other_borrow.kind,
        };
        let mismatch_proc = temp.path().join("mismatch-proc");
        make_proc(&mismatch_proc, pid.cast_unsigned(), borrow.fd, &quarantine);
        assert_linux_scoped_descriptor_authority(
            &quarantine,
            &mismatch_proc,
            deadline,
            &mismatched_borrow,
        );

        // Keeping the FD alive must not excuse replacement of its witnessed slot.
        let retained_path = temp.path().join("retained-quarantine");
        std::fs::rename(&quarantine, &retained_path).unwrap();
        std::fs::create_dir(&quarantine).unwrap();
        let replaced_proc = temp.path().join("replaced-proc");
        make_proc(
            &replaced_proc,
            pid.cast_unsigned(),
            borrow.fd,
            &retained_path,
        );
        assert_linux_scoped_descriptor_authority(&retained_path, &replaced_proc, deadline, &borrow);

        let uncertain_proc = temp.path().join("uncertain-proc");
        let uncertain = fake_linux_process(&uncertain_proc, pid.cast_unsigned(), uid, 44);
        std::os::unix::fs::symlink(&quarantine, uncertain.join(format!("fd/{}", borrow.fd)))
            .unwrap();
        assert!(matches!(
            super::quarantine_has_open_descriptors_with_info_reader_until_scoped(
                &quarantine,
                &uncertain_proc,
                deadline,
                |path| std::fs::read_to_string(path),
                Some(&borrow),
            )
            .unwrap(),
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::InspectionGap {
                reason: super::CloseWriterGap::DescriptorChanged,
                ..
            })
        ));
    }

    #[cfg(target_os = "linux")]
    fn fake_linux_readonly_descriptor(
        root: &Path,
        process_pid: u32,
        uid: libc::uid_t,
        fd: i32,
        target: &Path,
    ) {
        let process = fake_linux_process(root, process_pid, uid, 44);
        std::os::unix::fs::symlink(target, process.join(format!("fd/{fd}"))).unwrap();
        std::fs::write(
            process.join(format!("fdinfo/{fd}")),
            "pos:\t0\nflags:\t0100000\n",
        )
        .unwrap();
    }

    #[cfg(target_os = "linux")]
    fn capture_linux_descriptor_test_slot(
        path: &Path,
        slot_name: &str,
    ) -> super::OwnedDeletionSlot {
        let parent = super::open_deletion_parent(path.parent().unwrap()).unwrap();
        let name = std::ffi::CString::new(slot_name).unwrap();
        let identity = super::DeletionEntryIdentity::from_stat(
            &super::deletion_slot_stat(&parent, &name).unwrap(),
        );
        super::OwnedDeletionSlot::capture(&parent, &name, identity).unwrap()
    }

    #[cfg(target_os = "linux")]
    fn assert_linux_unscoped_directory_authority(
        quarantine: &Path,
        proc_root: &Path,
        deadline: std::time::Instant,
    ) {
        assert!(matches!(
            super::quarantine_has_open_descriptors_with_info_reader_until(
                quarantine,
                proc_root,
                deadline,
                |path| std::fs::read_to_string(path),
            )
            .unwrap(),
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::Authority {
                authority: super::CloseWriterAuthority::DirectoryDescriptor(_),
                ..
            })
        ));
    }

    #[cfg(target_os = "linux")]
    fn assert_linux_scoped_descriptor_repeatedly_exempt(
        quarantine: &Path,
        proc_root: &Path,
        deadline: std::time::Instant,
        borrow: &super::SelfDeletionDescriptorBorrow<'_>,
    ) {
        // Check the initial scan and two repeats against the same live witness.
        for _ in 0..3 {
            assert_eq!(
                super::quarantine_has_open_descriptors_with_info_reader_until_scoped(
                    quarantine,
                    proc_root,
                    deadline,
                    |path| std::fs::read_to_string(path),
                    Some(borrow),
                )
                .unwrap(),
                super::ExternalWriterEvidence::NoPositiveEvidence
            );
        }
    }

    #[cfg(target_os = "linux")]
    fn assert_linux_scoped_descriptor_authority(
        quarantine: &Path,
        proc_root: &Path,
        deadline: std::time::Instant,
        borrow: &super::SelfDeletionDescriptorBorrow<'_>,
    ) {
        assert!(matches!(
            super::quarantine_has_open_descriptors_with_info_reader_until_scoped(
                quarantine,
                proc_root,
                deadline,
                |path| std::fs::read_to_string(path),
                Some(borrow),
            )
            .unwrap(),
            super::ExternalWriterEvidence::Observed(
                super::CloseWriterObservation::Authority { .. }
            )
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_readonly_descriptor_position_changes_are_not_writer_gaps() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        let file = quarantine.join("read-only-file");
        std::fs::write(&file, "data").unwrap();
        // SAFETY: geteuid has no preconditions and does not inspect processes.
        let process = fake_linux_process(&proc_root, 1274, unsafe { libc::geteuid() }, 44);
        std::os::unix::fs::symlink(&file, process.join("fd/3")).unwrap();
        std::fs::write(process.join("fdinfo/3"), "pos:\t0\nflags:\t0100000\n").unwrap();
        let mut reads = 0;
        let evidence = super::quarantine_has_open_descriptors_with_info_reader(
            &quarantine,
            &proc_root,
            |path| {
                let info = std::fs::read_to_string(path)?;
                reads += 1;
                std::fs::write(path, "pos:\t4\nflags:\t0100000\n")?;
                Ok(info)
            },
        )
        .unwrap();
        assert_eq!(reads, 2);
        assert_eq!(evidence, super::ExternalWriterEvidence::NoPositiveEvidence);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_descriptor_scan_retains_inventory_and_descriptor_gaps() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        assert!(matches!(
            super::quarantine_has_open_descriptors_in(&quarantine, &proc_root).unwrap(),
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::InspectionGap {
                pid: None,
                ..
            })
        ));
        // SAFETY: geteuid has no preconditions.
        let process = fake_linux_process(&proc_root, 1274, unsafe { libc::geteuid() }, 44);
        std::os::unix::fs::symlink(&quarantine, process.join("fd/3")).unwrap();
        assert!(matches!(
            super::quarantine_has_open_descriptors_in(&quarantine, &proc_root).unwrap(),
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::InspectionGap {
                reason: super::CloseWriterGap::DescriptorChanged,
                ..
            })
        ));
        std::fs::write(process.join("fdinfo/3"), "flags:\tnot-octal\n").unwrap();
        assert!(matches!(
            super::quarantine_has_open_descriptors_in(&quarantine, &proc_root).unwrap(),
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::InspectionGap {
                reason: super::CloseWriterGap::Malformed,
                ..
            })
        ));
        std::fs::remove_file(process.join("fd/3")).unwrap();
        std::fs::write(process.join("fd/3"), "not a link").unwrap();
        assert!(matches!(
            super::quarantine_has_open_descriptors_in(&quarantine, &proc_root).unwrap(),
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::InspectionGap {
                reason: super::CloseWriterGap::DescriptorChanged,
                ..
            })
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_descriptor_scan_retains_attributed_unavailable_inventory() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        // SAFETY: geteuid has no preconditions.
        let process = fake_linux_process(&proc_root, 1274, unsafe { libc::geteuid() }, 44);
        std::fs::remove_dir(process.join("fd")).unwrap();
        assert!(matches!(
            super::quarantine_has_open_descriptors_in(&quarantine, &proc_root).unwrap(),
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::InspectionGap {
                detector: super::CloseWriterDetector::LinuxDescriptor,
                pid: Some(1274),
                reason: super::CloseWriterGap::Unavailable,
            })
        ));
        assert!(quarantine.is_dir());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_cwd_scan_proves_namespace_authority_and_fails_closed_on_gaps() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        let process = fake_linux_process(&proc_root, 3, 1, 42);
        std::fs::remove_file(process.join("cwd")).unwrap();
        assert!(matches!(
            super::quarantine_has_process_cwd_in(&quarantine, &proc_root, 1).unwrap(),
            super::ExternalWriterEvidence::Observed(
                super::CloseWriterObservation::InspectionGap { .. }
            )
        ));
        std::os::unix::fs::symlink(&quarantine, process.join("cwd")).unwrap();
        assert!(matches!(
            super::quarantine_has_process_cwd_in(&quarantine, &proc_root, 1).unwrap(),
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::Authority {
                authority: super::CloseWriterAuthority::WorkingDirectory,
                ..
            })
        ));
        std::fs::write(process.join("status"), "malformed credentials").unwrap();
        assert!(matches!(
            super::quarantine_has_process_cwd_in(&quarantine, &proc_root, 1).unwrap(),
            super::ExternalWriterEvidence::Observed(
                super::CloseWriterObservation::InspectionGap { .. }
            )
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_mapping_scan_requires_writable_shared_authority() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        let process = fake_linux_process(&proc_root, 3, 1, 42);
        let mapped = quarantine.join("mapped file");
        for permissions in ["r--s", "rw-p", "rw-s"] {
            let mut maps = b"1000-2000 rw-s 00000000 00:00 1 /unrelated/\xff\n".to_vec();
            maps.extend_from_slice(
                format!(
                    "0000-1000 {permissions} 00000000 00:00 1 {}\n",
                    mapped.display()
                )
                .as_bytes(),
            );
            std::fs::write(process.join("maps"), maps).unwrap();
            let evidence =
                super::quarantine_has_writable_mappings_in(&quarantine, &proc_root, 1).unwrap();
            if permissions == "rw-s" {
                assert!(
                    matches!(evidence, super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::Authority { matched_path, authority: super::CloseWriterAuthority::WritableSharedMapping, .. }) if matched_path == mapped)
                );
            } else {
                assert_eq!(evidence, super::ExternalWriterEvidence::NoPositiveEvidence);
            }
        }
        std::fs::remove_file(process.join("maps")).unwrap();
        assert!(matches!(
            super::quarantine_has_writable_mappings_in(&quarantine, &proc_root, 1).unwrap(),
            super::ExternalWriterEvidence::Observed(
                super::CloseWriterObservation::InspectionGap { .. }
            )
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cwd_and_mapping_scans_treat_unavailable_proc_inventory_as_gap() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        std::fs::write(&proc_root, b"not a proc directory").unwrap();

        for evidence in [
            super::quarantine_has_process_cwd_in(&quarantine, &proc_root, 1).unwrap(),
            super::quarantine_has_writable_mappings_in(&quarantine, &proc_root, 1).unwrap(),
        ] {
            assert!(matches!(
                evidence,
                super::ExternalWriterEvidence::Observed(
                    super::CloseWriterObservation::InspectionGap { .. }
                )
            ));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_pid_reuse_during_observation_retains_gap() {
        let temp = tempfile::tempdir().unwrap();
        let quarantine = temp.path().join("quarantine");
        let proc_root = temp.path().join("proc");
        std::fs::create_dir(&quarantine).unwrap();
        let process = fake_linux_process(&proc_root, 3, 1, 42);
        let evidence = super::linux_writer_scan(
            &quarantine,
            &proc_root,
            1,
            super::CloseWriterDetector::LinuxCwd,
            |_, _| {
                let stat = std::fs::read_to_string(process.join("stat")).unwrap();
                std::fs::write(process.join("stat"), stat.replace(" 42", " 43")).unwrap();
                Ok(Some((
                    quarantine.clone(),
                    super::CloseWriterAuthority::WorkingDirectory,
                )))
            },
        )
        .unwrap();
        assert!(matches!(
            evidence,
            super::ExternalWriterEvidence::Observed(super::CloseWriterObservation::InspectionGap {
                reason: super::CloseWriterGap::ProcessChanged,
                ..
            })
        ));
    }
}
