//! Exact process observation and the guardian that ends Chrome when its owner dies.
//!
//! Functions reachable from [`watch`] without a process group allocate nothing
//! and make only raw system calls, because that path also runs in a child forked
//! from a multi-threaded process.

use phoenix_core::process_identity::ProcessIdentity;
use std::io;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(100);
/// Time for Chrome to flush its profile after SIGTERM before SIGKILL.
const TERMINATE_GRACE: Duration = Duration::from_secs(2);
const TERMINATE_LIMIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Observed {
    Live {
        start_time: u128,
        group: libc::pid_t,
        uid: libc::uid_t,
    },
    /// Absent, or every thread has exited and only its parent's wait is left.
    Gone,
    /// The host would not say. Never evidence of death.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presence {
    Present,
    /// The exact process is gone, whether or not its PID has been reused.
    Gone,
    Unknown,
}

pub(crate) fn presence(expected: ProcessIdentity) -> Presence {
    match observe(expected.pid) {
        Observed::Live { start_time, .. } if start_time == expected.start_time => Presence::Present,
        Observed::Live { .. } | Observed::Gone => Presence::Gone,
        Observed::Unknown => Presence::Unknown,
    }
}

/// Only ESRCH says a process does not exist. Every other failure, denial
/// included, says nothing about it.
fn observation_failure(errno: Option<i32>) -> Observed {
    if errno == Some(libc::ESRCH) {
        Observed::Gone
    } else {
        Observed::Unknown
    }
}

fn missing_errno() -> Observed {
    observation_failure(io::Error::last_os_error().raw_os_error())
}

/// Whether `pid` is another user's process, or no process at all. False when
/// neither is established.
#[cfg(target_os = "linux")]
pub(crate) fn beyond_reach(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // Unlike file ownership under /proc, permission to signal also identifies
    // this user's processes when they are not dumpable.
    // SAFETY: signal 0 only checks permission and existence.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return false;
    }
    matches!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::EPERM | libc::ESRCH)
    )
}

/// Whether `pid` is another user's process, or no process at all. False when
/// neither is established.
#[cfg(target_os = "macos")]
pub(crate) fn beyond_reach(pid: u32) -> bool {
    /// `struct proc_bsdshortinfo` and its flavor, from libproc. Unlike the full
    /// record it is readable for every user's processes.
    #[repr(C)]
    struct ShortInfo {
        ids: [u32; 4],
        name: [u8; 16],
        flags: u32,
        uid: libc::uid_t,
        rest: [u32; 6],
    }
    const PROC_PIDT_SHORTBSDINFO: libc::c_int = 13;
    let Ok(pid) = libc::c_int::try_from(pid) else {
        return false;
    };
    let mut info = ShortInfo {
        ids: [0; 4],
        name: [0; 16],
        flags: 0,
        uid: 0,
        rest: [0; 6],
    };
    let Ok(size) = libc::c_int::try_from(std::mem::size_of::<ShortInfo>()) else {
        return false;
    };
    // SAFETY: the buffer is writable and its exact size is supplied.
    let read = unsafe {
        *libc::__error() = 0;
        libc::proc_pidinfo(pid, PROC_PIDT_SHORTBSDINFO, 0, (&raw mut info).cast(), size)
    };
    if read == size {
        // SAFETY: geteuid has no preconditions.
        return info.uid != unsafe { libc::geteuid() };
    }
    missing_errno() == Observed::Gone
}

/// Where a process identity means anything: one boot of one host and, on Linux,
/// one PID namespace.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct HostScope {
    host: String,
    boot: String,
    pid_namespace: String,
}

pub(crate) fn boot_identity() -> Option<String> {
    host_scope().map(|scope| scope.boot)
}

#[cfg(target_os = "linux")]
pub(crate) fn host_scope() -> Option<HostScope> {
    let line = |path: &str| {
        std::fs::read_to_string(path)
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    Some(HostScope {
        host: line("/etc/machine-id")?,
        boot: line("/proc/sys/kernel/random/boot_id")?,
        pid_namespace: std::fs::read_link("/proc/self/ns/pid")
            .ok()?
            .to_str()?
            .to_owned(),
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn host_scope() -> Option<HostScope> {
    let mut host = [0_u8; 16];
    let wait = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    let mut boot = [0_u8; 64];
    let mut length = boot.len();
    // SAFETY: both buffers are writable and their sizes are exact.
    let failed = unsafe {
        libc::gethostuuid(host.as_mut_ptr(), &raw const wait) != 0
            || libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                boot.as_mut_ptr().cast(),
                &raw mut length,
                std::ptr::null_mut(),
                0,
            ) != 0
    };
    if failed {
        return None;
    }
    let boot = std::str::from_utf8(boot.get(..length)?)
        .ok()?
        .trim_end_matches('\0');
    if boot.is_empty() {
        return None;
    }
    Some(HostScope {
        host: uuid::Uuid::from_bytes(host).to_string(),
        boot: boot.to_owned(),
        // macOS has no PID namespaces.
        pid_namespace: "host".to_owned(),
    })
}

#[cfg(target_os = "macos")]
fn bsd_info(pid: u32) -> Result<libc::proc_bsdinfo, Observed> {
    let Ok(pid) = libc::c_int::try_from(pid) else {
        return Err(Observed::Unknown);
    };
    // SAFETY: proc_bsdinfo is plain data for which zero is a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let Ok(size) = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()) else {
        return Err(Observed::Unknown);
    };
    // SAFETY: the buffer is writable and its exact size is supplied.
    let read = unsafe {
        *libc::__error() = 0;
        libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
    };
    if read == size {
        Ok(info)
    } else {
        Err(missing_errno())
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn observe(pid: u32) -> Observed {
    match bsd_info(pid) {
        Ok(info) if info.pbi_status == libc::SZOMB => Observed::Gone,
        Ok(info) => match libc::pid_t::try_from(info.pbi_pgid) {
            Ok(group) => Observed::Live {
                start_time: u128::from(info.pbi_start_tvsec) * 1_000_000
                    + u128::from(info.pbi_start_tvusec),
                group,
                uid: info.pbi_uid,
            },
            Err(_) => Observed::Unknown,
        },
        Err(observed) => observed,
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn observe(pid: u32) -> Observed {
    let mut path = [0_u8; 32];
    let mut length = 0;
    let mut put = |bytes: &[u8]| {
        for byte in bytes {
            path[length] = *byte;
            length += 1;
        }
    };
    let mut digits = [0_u8; 10];
    let mut first = digits.len();
    let mut rest = pid;
    loop {
        first -= 1;
        digits[first] = b'0' + u8::try_from(rest % 10).unwrap_or(0);
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    put(b"/proc/");
    put(&digits[first..]);
    put(b"/stat\0");
    // SAFETY: path is NUL-terminated and the descriptor is closed below.
    let descriptor = unsafe { libc::open(path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if descriptor < 0 {
        return match io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOENT | libc::ESRCH) => Observed::Gone,
            _ => Observed::Unknown,
        };
    }
    let mut buffer = [0_u8; 1024];
    // SAFETY: both pointers refer to local storage of the stated size.
    let (read, uid) = unsafe {
        let mut metadata: libc::stat = std::mem::zeroed();
        let uid = if libc::fstat(descriptor, &raw mut metadata) == 0 {
            metadata.st_uid
        } else {
            libc::uid_t::MAX
        };
        let read = libc::read(descriptor, buffer.as_mut_ptr().cast(), buffer.len());
        let failure = (read < 0).then(missing_errno);
        libc::close(descriptor);
        if let Some(failure) = failure {
            return failure;
        }
        (read, uid)
    };
    let Ok(read) = usize::try_from(read) else {
        return Observed::Unknown;
    };
    parse_stat(&buffer[..read], uid)
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat(stat: &[u8], uid: libc::uid_t) -> Observed {
    let number = |field: Option<&[u8]>| -> Option<u128> {
        let field = field.filter(|field| !field.is_empty())?;
        let mut value = 0_u128;
        for byte in field {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value
                .checked_mul(10)?
                .checked_add(u128::from(byte - b'0'))?;
        }
        Some(value)
    };
    let Some(close) = stat.iter().rposition(|byte| *byte == b')') else {
        return Observed::Unknown;
    };
    let mut fields = stat[close + 1..]
        .split(u8::is_ascii_whitespace)
        .filter(|field| !field.is_empty());
    let state = fields.next();
    let _parent = fields.next();
    let group = number(fields.next());
    let threads = number(fields.nth(14));
    let start_time = number(fields.nth(1));
    match (state, group, start_time) {
        // A thread group's leader shows as a zombie as soon as that one thread
        // has exited. While others remain the process can still touch files.
        (Some(b"Z" | b"X"), _, _) if threads.is_some_and(|threads| threads <= 1) => Observed::Gone,
        (Some(_), Some(group), Some(start_time)) => match libc::pid_t::try_from(group) {
            Ok(group) => Observed::Live {
                start_time,
                group,
                uid,
            },
            Err(_) => Observed::Unknown,
        },
        _ => Observed::Unknown,
    }
}

/// Every process the host lists. An error is never an empty list.
#[cfg(target_os = "macos")]
pub(crate) fn all_pids() -> io::Result<Vec<u32>> {
    const PROC_ALL_PIDS: u32 = 1;
    let mut pids = vec![0 as libc::pid_t; 4096];
    loop {
        let capacity =
            libc::c_int::try_from(std::mem::size_of_val(&pids[..])).map_err(io::Error::other)?;
        // SAFETY: the buffer is writable and its exact byte size is supplied.
        let bytes =
            unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, pids.as_mut_ptr().cast(), capacity) };
        if bytes <= 0 {
            return Err(io::Error::last_os_error());
        }
        // A full buffer may be a truncated listing.
        if bytes < capacity {
            let count = usize::try_from(bytes).map_err(io::Error::other)?
                / std::mem::size_of::<libc::pid_t>();
            pids.truncate(count);
            return Ok(pids
                .into_iter()
                .filter_map(|pid| u32::try_from(pid).ok())
                .filter(|pid| *pid != 0)
                .collect());
        }
        pids.resize(pids.len() * 2, 0);
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn all_pids() -> io::Result<Vec<u32>> {
    let mut pids = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        if let Some(pid) = entry?
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        {
            pids.push(pid);
        }
    }
    Ok(pids)
}

/// The process's arguments, or `None` when the host will not show them.
#[cfg(target_os = "macos")]
pub(crate) fn arguments(pid: u32) -> Option<Vec<Vec<u8>>> {
    let mut name = [
        libc::CTL_KERN,
        libc::KERN_PROCARGS2,
        libc::c_int::try_from(pid).ok()?,
    ];
    let mut buffer = vec![0_u8; 1 << 20];
    let mut size = buffer.len();
    // SAFETY: name and buffer are live for the call and their sizes are exact.
    let result = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    let buffer = buffer.get(..size)?;
    let (count, rest) = buffer.split_first_chunk::<4>()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    // The executable path is followed by NUL padding, then the arguments.
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    let rest = &rest[path_end..];
    let first = rest.iter().position(|byte| *byte != 0)?;
    Some(
        rest[first..]
            .split(|byte| *byte == 0)
            .take(count)
            .map(<[u8]>::to_vec)
            .collect(),
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn arguments(pid: u32) -> Option<Vec<Vec<u8>>> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    Some(bytes.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect())
}

/// Signal exactly `target`, still in `group` when one is named.
fn signal(target: ProcessIdentity, group: Option<libc::pid_t>, number: libc::c_int) {
    let Observed::Live {
        start_time,
        group: observed_group,
        ..
    } = observe(target.pid)
    else {
        return;
    };
    if start_time != target.start_time || group.is_some_and(|group| group != observed_group) {
        return;
    }
    if let Ok(pid) = libc::pid_t::try_from(target.pid) {
        if pid > 1 {
            // SAFETY: the birth identity was matched immediately above.
            unsafe { libc::kill(pid, number) };
        }
    }
}

/// End the exact launch `root`, and with `group` the members of the process
/// group it leads. Returns whether all of them were observed gone.
///
/// A member is only ever signalled if it was seen in the group while the root
/// was provably alive, so a later reuse of the group number cannot be hit.
pub(crate) fn terminate(root: ProcessIdentity, group: bool) -> bool {
    terminate_among(root, group, all_pids)
}

fn terminate_among(
    root: ProcessIdentity,
    group: bool,
    mut list: impl FnMut() -> io::Result<Vec<u32>>,
) -> bool {
    let Ok(root_group) = libc::pid_t::try_from(root.pid) else {
        return false;
    };
    let member_group = group.then_some(root_group);
    let started = Instant::now();
    let mut members: Vec<ProcessIdentity> = Vec::new();
    let mut asked = false;
    loop {
        // Members are learned before the root is asked to exit: afterwards
        // nothing would show that the group number is still this launch's.
        let mut group_empty = true;
        if group {
            let listing = list();
            group_empty = listing.is_ok();
            let mut seen = Vec::new();
            for pid in listing.unwrap_or_default() {
                if let Observed::Live {
                    start_time,
                    group: observed,
                    ..
                } = observe(pid)
                {
                    if observed == root_group {
                        group_empty = false;
                        seen.push(ProcessIdentity { pid, start_time });
                    }
                }
            }
            if presence(root) == Presence::Present {
                seen.retain(|identity| !members.contains(identity));
                members.extend(seen);
            }
        }
        if !asked {
            signal(root, member_group, libc::SIGTERM);
            asked = true;
        }
        let gone = |process: &ProcessIdentity| presence(*process) == Presence::Gone;
        if gone(&root) && members.iter().all(gone) && group_empty {
            return true;
        }
        if started.elapsed() >= TERMINATE_LIMIT {
            return false;
        }
        if started.elapsed() >= TERMINATE_GRACE {
            for member in &members {
                signal(*member, member_group, libc::SIGKILL);
            }
            signal(root, member_group, libc::SIGKILL);
        }
        std::thread::sleep(POLL / 5);
    }
}

fn sleep_raw() {
    let interval = libc::timespec {
        tv_sec: 0,
        tv_nsec: 100_000_000,
    };
    // SAFETY: interval is a valid timespec; an early wake only polls sooner.
    unsafe { libc::nanosleep(&raw const interval, std::ptr::null_mut()) };
}

/// Block until the launch ends, or end it once its owner is gone. Two
/// consecutive observations are required for either conclusion.
fn watch(root: ProcessIdentity, owner: ProcessIdentity, group: bool) {
    let (mut root_gone, mut owner_gone) = (0_u8, 0_u8);
    loop {
        let root_presence = presence(root);
        let owner_presence = presence(owner);
        root_gone = if root_presence == Presence::Gone {
            root_gone + 1
        } else {
            0
        };
        owner_gone = if owner_presence == Presence::Gone {
            owner_gone + 1
        } else {
            0
        };
        if root_gone >= 2 {
            return;
        }
        if owner_gone >= 2 {
            if group {
                terminate(root, true);
            } else {
                signal(root, None, libc::SIGKILL);
            }
            return;
        }
        sleep_raw();
    }
}

/// Leave the owner's session and drop everything inherited from it. Raw calls
/// only.
fn detach(keep_stdout: bool) {
    // SAFETY: plain descriptor, signal and session calls in a fresh child.
    unsafe {
        libc::setsid();
        libc::chdir(c"/".as_ptr());
        libc::signal(libc::SIGTERM, libc::SIG_DFL);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        if null >= 0 {
            libc::dup2(null, 0);
            if !keep_stdout {
                libc::dup2(null, 1);
            }
            libc::dup2(null, 2);
        }
        #[cfg(target_os = "linux")]
        if libc::syscall(libc::SYS_close_range, 3_u32, u32::MAX, 0_u32) == 0 {
            return;
        }
        for descriptor in 3..libc::getdtablesize().min(1 << 20) {
            libc::close(descriptor);
        }
    }
}

/// Spawn the guardian for the current process, which is about to exec Chrome,
/// and return once the guardian is watching.
#[cfg(unix)]
pub(crate) fn spawn_from_shim(owner: ProcessIdentity) -> io::Result<()> {
    use std::io::Read as _;
    use std::os::unix::process::CommandExt as _;
    let pid = std::process::id();
    let root = phoenix_core::process_identity::current_process_identity(pid)
        .ok_or_else(|| io::Error::other("Chrome launch identity is not observable"))?;
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .arg0("phoenix-chrome-guard")
        .arg(pid.to_string())
        .env_clear()
        .env(GUARD_ENV, format!("{}:{}", encode(root), encode(owner)))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let mut ready = [0_u8; 1];
    let armed = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Chrome guardian has no readiness pipe"))?
        .read_exact(&mut ready);
    child.wait()?;
    armed.map_err(|_| io::Error::other("Chrome guardian did not start"))
}

const GUARD_ENV: &str = "PHOENIX_INTERNAL_CHROME_GUARD";

pub(crate) fn encode(identity: ProcessIdentity) -> String {
    format!("{}:{}", identity.pid, identity.start_time)
}

pub(crate) fn decode(text: &str) -> Option<ProcessIdentity> {
    let (pid, start_time) = text.split_once(':')?;
    Some(ProcessIdentity {
        pid: pid.parse().ok()?,
        start_time: start_time.parse().ok()?,
    })
}

/// Serve a guardian request, if this process was started as one. Never returns
/// normally when it was.
#[cfg(unix)]
pub(crate) fn enter_guard() -> io::Result<()> {
    let Some(request) = std::env::var_os(GUARD_ENV) else {
        return Ok(());
    };
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid Chrome guard request");
    let request = request.to_str().ok_or_else(invalid)?;
    let separator = request
        .match_indices(':')
        .nth(1)
        .map(|(index, _)| index)
        .ok_or_else(invalid)?;
    let (root, owner) = request.split_at(separator);
    let root = decode(root).ok_or_else(invalid)?;
    let owner = owner
        .strip_prefix(':')
        .and_then(decode)
        .ok_or_else(invalid)?;
    // Reparent away from Chrome's root, so the guardian is never one of the
    // launch's own descendants.
    // SAFETY: this entry point runs before threads or a runtime exist.
    match unsafe { libc::fork() } {
        -1 => return Err(io::Error::last_os_error()),
        0 => {}
        _ => std::process::exit(0),
    }
    detach(true);
    if presence(root) != Presence::Present {
        std::process::exit(1);
    }
    // SAFETY: stdout is the shim's readiness pipe; replacing it releases that pipe.
    unsafe {
        let ready = libc::write(1, b"R".as_ptr().cast(), 1);
        libc::dup2(0, 1);
        if ready != 1 {
            libc::_exit(1);
        }
    }
    watch(root, owner, true);
    std::process::exit(0);
}

/// Guard an already running root-only launch from a process with no exec shim.
/// A death of the owner between spawning Chrome and this call is not covered.
#[cfg(unix)]
pub(crate) fn fork_guard(root: ProcessIdentity) -> io::Result<()> {
    let owner = phoenix_core::process_identity::current_process_identity(std::process::id())
        .ok_or_else(|| io::Error::other("owner identity is not observable"))?;
    // SAFETY: the child runs only raw system calls before _exit.
    let intermediate = unsafe { libc::fork() };
    if intermediate == -1 {
        return Err(io::Error::last_os_error());
    }
    if intermediate == 0 {
        // SAFETY: as above; the intermediate exits so the guardian is not a
        // child this process would have to reap.
        unsafe {
            match libc::fork() {
                0 => {
                    detach(false);
                    watch(root, owner, false);
                    libc::_exit(0)
                }
                -1 => libc::_exit(1),
                _ => libc::_exit(0),
            }
        }
    }
    loop {
        let mut status = 0;
        // SAFETY: waits for the exact child forked above.
        let waited = unsafe { libc::waitpid(intermediate, &raw mut status, 0) };
        if waited == intermediate {
            return if status == 0 {
                Ok(())
            } else {
                Err(io::Error::other("Chrome guardian could not be forked"))
            };
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{observe, parse_stat, presence, Observed, Presence};
    use phoenix_core::process_identity::{current_process_identity, ProcessIdentity};

    #[test]
    fn observation_agrees_with_the_shared_process_identity() {
        let own = current_process_identity(std::process::id()).unwrap();
        assert!(matches!(
            observe(own.pid),
            Observed::Live { start_time, .. } if start_time == own.start_time
        ));
        assert_eq!(presence(own), Presence::Present);
        let reused = ProcessIdentity {
            start_time: own.start_time + 1,
            ..own
        };
        assert_eq!(presence(reused), Presence::Gone);
    }

    #[test]
    fn only_esrch_proves_absence() {
        assert_eq!(
            super::observation_failure(Some(libc::ESRCH)),
            Observed::Gone
        );
        for errno in [
            Some(libc::EPERM),
            Some(libc::EACCES),
            Some(libc::EIO),
            Some(0),
            None,
        ] {
            assert_eq!(super::observation_failure(errno), Observed::Unknown);
        }
    }

    /// PID 1 exists, and an unprivileged observer may be denied sight of it.
    #[test]
    fn a_process_of_another_user_is_never_gone() {
        assert_ne!(observe(1), Observed::Gone);
    }

    #[test]
    fn the_host_scope_is_stable_and_complete() {
        let scope = super::host_scope();
        assert_eq!(scope, super::host_scope());
        #[cfg(target_os = "macos")]
        assert!(scope.is_some());
    }

    /// The kernel's own rendering of an exited leader with a running thread.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_whose_leader_exited_before_its_threads_is_not_gone() {
        extern "C" fn pause(_: *mut libc::c_void) -> *mut libc::c_void {
            // SAFETY: pause has no preconditions.
            unsafe { libc::pause() };
            std::ptr::null_mut()
        }
        // SAFETY: the child makes only raw calls, ends its leader thread, and
        // is killed and reaped below.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            unsafe {
                let mut thread = std::mem::zeroed();
                libc::pthread_create(
                    &raw mut thread,
                    std::ptr::null(),
                    pause,
                    std::ptr::null_mut(),
                );
                libc::syscall(libc::SYS_exit, 0);
            }
        }
        assert!(pid > 0);
        let process = u32::try_from(pid).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let zombie = loop {
            let stat = std::fs::read_to_string(format!("/proc/{process}/stat")).unwrap();
            if stat.rsplit_once(") ").unwrap().1.starts_with('Z') {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            // test-timing-allow: poll a kernel state under a liveness deadline.
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let observed = observe(process);
        // SAFETY: the exact unreaped child forked above.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
        assert!(zombie, "the leader never became a zombie");
        assert!(matches!(observed, Observed::Live { .. }), "{observed:?}");
    }

    /// The group's member ignores SIGTERM, so only the escalation can end it.
    #[test]
    fn termination_kills_group_members_that_ignore_sigterm() {
        use std::io::BufRead as _;
        use std::os::unix::process::CommandExt as _;
        let mut leader = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "(trap '' TERM; exec /bin/sleep 300) & echo $!; exec /bin/sleep 300",
            ])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(leader.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let root = current_process_identity(leader.id()).unwrap();
        let member = current_process_identity(line.trim().parse().unwrap()).unwrap();
        let ended = super::terminate(root, true);
        let survived = presence(member) == Presence::Present;
        super::signal(member, None, libc::SIGKILL);
        leader.wait().unwrap();
        assert!(!survived, "a group member outlived the launch");
        assert!(ended);
    }

    /// The member shows up only once the root is gone, so nothing proves it
    /// belongs to the launch. It must be left to end by itself, past the grace
    /// after which known members are killed, and nothing may be reported done
    /// while it runs.
    #[test]
    fn termination_neither_kills_nor_forgets_members_it_never_learned() {
        use std::io::BufRead as _;
        use std::os::unix::process::CommandExt as _;
        let directory = tempfile::tempdir().unwrap();
        let finished = directory.path().join("finished");
        let mut leader = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "(/bin/sleep 3; : > \"$0\") & echo ready; exec /bin/sleep 300",
            ])
            .arg(&finished)
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(leader.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let root = current_process_identity(leader.id()).unwrap();
        let ended = super::terminate_among(root, true, || {
            let mut pids = super::all_pids()?;
            if presence(root) != Presence::Gone {
                pids.retain(|pid| *pid == root.pid);
            }
            Ok(pids)
        });
        leader.wait().unwrap();
        assert!(finished.exists(), "an unproven member was signalled");
        assert!(ended);
    }

    /// The child ends by itself with status 0 unless something killed it.
    #[test]
    fn a_signal_reaches_only_the_exact_process_in_the_named_group() {
        use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
        let spawn = || {
            std::process::Command::new("/bin/sh")
                .args(["-c", "read line; exit 0"])
                .stdin(std::process::Stdio::piped())
                .process_group(0)
                .spawn()
                .unwrap()
        };
        let mut child = spawn();
        let identity = current_process_identity(child.id()).unwrap();
        let reused = ProcessIdentity {
            start_time: identity.start_time + 1,
            ..identity
        };
        let group = libc::pid_t::try_from(identity.pid).unwrap();
        super::signal(reused, None, libc::SIGKILL);
        super::signal(reused, Some(group), libc::SIGKILL);
        super::signal(identity, Some(1), libc::SIGKILL);
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success(), "a mismatch was signalled");

        for named in [None, Some(())] {
            let mut child = spawn();
            let identity = current_process_identity(child.id()).unwrap();
            let group = named.map(|()| libc::pid_t::try_from(identity.pid).unwrap());
            super::signal(identity, group, libc::SIGKILL);
            assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
        }
    }

    #[test]
    fn a_failed_process_listing_is_not_an_empty_group() {
        use std::os::unix::process::CommandExt as _;
        let mut leader = std::process::Command::new("/bin/sleep")
            .arg("300")
            .process_group(0)
            .spawn()
            .unwrap();
        let root = current_process_identity(leader.id()).unwrap();
        // Every listing fails until three have failed with the root already gone
        // when they were asked for. Failing only once the root is seen gone would
        // let the root exit between that look and the listing, and end the wait
        // on a listing that succeeded.
        let mut failed_while_gone = 0;
        let ended = super::terminate_among(root, true, || {
            if failed_while_gone < 3 {
                if presence(root) == Presence::Gone {
                    failed_while_gone += 1;
                }
                return Err(std::io::Error::other("listing failed"));
            }
            super::all_pids()
        });
        leader.wait().unwrap();
        assert_eq!(failed_while_gone, 3, "a failed listing ended the wait");
        assert!(ended);
    }

    #[test]
    fn an_exited_unreaped_process_is_gone() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "read line"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let identity = current_process_identity(child.id()).unwrap();
        assert_eq!(presence(identity), Presence::Present);
        let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
        drop(child.stdin.take());
        // SAFETY: waits for the exact child without reaping it.
        assert_eq!(
            unsafe {
                libc::waitid(
                    libc::P_PID,
                    identity.pid,
                    &raw mut status,
                    libc::WEXITED | libc::WNOWAIT,
                )
            },
            0
        );
        assert_eq!(presence(identity), Presence::Gone);
        child.wait().unwrap();
    }

    const FIXTURE_ENV: &str = "PHOENIX_TEST_GUARDED_OWNER";

    /// Not a test of its own: the body runs in the process that
    /// `a_root_without_the_shim_dies_with_a_hard_killed_owner` kills.
    #[test]
    fn guarded_owner_fixture() {
        use std::io::Write as _;
        if std::env::var_os(FIXTURE_ENV).is_none() {
            return;
        }
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("300")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let root = current_process_identity(child.id()).unwrap();
        super::fork_guard(root).unwrap();
        println!("\nguarded={}", super::encode(root));
        std::io::stdout().flush().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_root_without_the_shim_dies_with_a_hard_killed_owner() {
        use std::io::BufRead as _;
        let mut owner = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "owner_guard::tests::guarded_owner_fixture",
                "--nocapture",
            ])
            .env(FIXTURE_ENV, "1")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let root = std::io::BufReader::new(owner.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .find_map(|line| super::decode(line.strip_prefix("guarded=")?))
            .expect("fixture publishes its root");
        assert_eq!(presence(root), Presence::Present);
        owner.kill().unwrap();
        owner.wait().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while presence(root) != Presence::Gone {
            if std::time::Instant::now() >= deadline {
                super::signal(root, None, libc::SIGKILL);
                panic!("root survived its owner");
            }
            // test-timing-allow: poll an external process exit under a liveness deadline.
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn linux_stat_parsing_fails_closed() {
        let stat = |state: &str| {
            format!("7 (a) b) {state} 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12345 0 0")
        };
        assert_eq!(
            parse_stat(stat("S").as_bytes(), 5),
            Observed::Live {
                start_time: 12345,
                group: 42,
                uid: 5
            }
        );
        assert_eq!(parse_stat(stat("Z").as_bytes(), 5), Observed::Gone);
        let exiting = "7 (a) Z 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 3 0 12345 0 0";
        assert_eq!(
            parse_stat(exiting.as_bytes(), 5),
            Observed::Live {
                start_time: 12345,
                group: 42,
                uid: 5
            },
            "other threads of an exited leader are still running"
        );
        for broken in ["", "7 (a) S 1 42", "7 (a) S 1 x 0 0"] {
            assert_eq!(parse_stat(broken.as_bytes(), 5), Observed::Unknown);
        }
    }
}
