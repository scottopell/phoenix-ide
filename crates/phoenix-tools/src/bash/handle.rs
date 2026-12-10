//! Bash handle — the durable identity of one spawned command.
//!
//! REQ-BASH-001/002/003/004/006: `Handle`, `HandleState`, `FinalCause`,
//! the single `transition_to_terminal` helper through which all state
//! writes pass, and the `ExitWatchPanicGuard` that publishes a sentinel
//! on waiter-task panic.
//!
//! Lock ordering (per `bash.allium` @guidance on `HandleProcessExited`
//! and `HandleKillPendingKernel`):
//!
//! - All `HandleState` writes go through [`Handle::transition_to_terminal`].
//!   It acquires the handle's `RwLock<Arc<HandleState>>` for write at
//!   exactly one point.
//! - [`Handle::transition_to_terminal`] refuses to regress from a terminal
//!   state (`Tombstoned`) back to live — the late-exit-vs-timer race fix.
//! - The watch-channel `exit_signal` is sent AFTER the state swap, so
//!   any `wait` caller that wakes on `changed()` and then re-reads the
//!   state observes the new (terminal) value.
//! - Kill-attempt bookkeeping lives in a separate `RwLock<Option<KillAttempt>>`
//!   on `Handle` rather than inside `LiveData`, so recording an attempt
//!   doesn't require swapping the `Arc<HandleState>` (which would
//!   invalidate readers' ring snapshots).

use phoenix_time::SystemTime;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use phoenix_core::process_identity::{current_process_identity, ProcessIdentity};
use phoenix_core::work_scope::{ResourceAuthority, ResourceScopeKey};
use tokio::sync::watch;
use tokio::sync::{Mutex, RwLock};

use super::ring::{RingBuffer, RingLine};

mod native_retirement;
pub use native_retirement::{NativeBashSignal, NativeBashSignalError};

/// Default tombstone tail size (REQ-BASH-006: `TOMBSTONE_TAIL_LINES`).
pub const TOMBSTONE_TAIL_LINES: usize = 2000;

/// Child-environment marker that binds a spawned bash process to its durable
/// Phoenix launch identity.
pub const BASH_LAUNCH_UUID_ENV_VAR: &str = "PHOENIX_BASH_LAUNCH_UUID";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BashLaunchIdentity {
    pub process: ProcessIdentity,
    pub launch_uuid: String,
}

impl BashLaunchIdentity {
    #[must_use]
    pub fn stable_identity(&self) -> String {
        format!(
            "pid:{}:start:{}:launch:{}",
            self.process.pid, self.process.start_time, self.launch_uuid
        )
    }
}

/// Globally unique opaque Bash handle identifier.
///
/// The `b-` prefix is presentation-only; callers must treat the complete value
/// as an opaque global identity and must not qualify it with an owner scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HandleId(pub String);

impl HandleId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for HandleId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

// `KillSignal` now lives in the phoenix-core domain crate (the bash tool input
// schema in `bash_types` co-owns it). Re-export at the historical path so
// `super::handle::KillSignal` / `crate::bash::handle::KillSignal`
// callers resolve unchanged.
pub use phoenix_core::domain::kill_signal::KillSignal;

/// Cause of a handle's transition to a terminal state.
///
/// Aligned with the `HandleStatus` enum in `bash.allium` — `Exited` and
/// `Killed` are the two terminal causes that `transition_to_terminal`
/// accepts. `KillPendingKernel` is a separate non-terminal status modeled
/// via [`KillAttempt`] on the live handle, NOT a `FinalCause`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalCause {
    /// Process exited with a kernel-supplied status code.
    Exited { exit_code: Option<i32> },
    /// Process terminated by signal — Phoenix-sent or external (oom-killer,
    /// external kill). `signal_number` is `None` when the kernel did not
    /// report one.
    Killed {
        exit_code: Option<i32>,
        signal_number: Option<i32>,
    },
}

/// Live data carried while the process is running (or in
/// `kill_pending_kernel` — the process is still alive in that state per
/// `KillPendingKernelImpliesAlive`).
#[derive(Debug)]
pub struct LiveData {
    /// Process group id. Used for signaling the entire group via `kill(-pgid, sig)`.
    pub pgid: i32,
    /// Native pid (informational; matching `Handle.pid` in the Allium spec).
    pub pid: u32,
    /// Output ring. `Mutex` rather than `RwLock` because reader tasks
    /// always need exclusive write access on append; peek readers hold
    /// it briefly to snapshot a window.
    pub ring: Mutex<RingBuffer>,
}

/// Phoenix-side bookkeeping for a kill that is still pending in the kernel.
#[derive(Debug, Clone, Copy)]
pub struct KillAttempt {
    pub signal_sent: KillSignal,
    pub attempted_at: SystemTime,
}

/// Tombstone — written exactly once when the handle transitions to a
/// fully terminal state (`Exited` or `Killed`). Replaces the live ring.
#[derive(Debug)]
pub struct Tombstone {
    pub final_cause: FinalCause,
    pub exit_code: Option<i32>,
    /// The signal that terminated the process, when known. Optional;
    /// matches `Handle.signal_number` in the Allium spec.
    pub signal_number: Option<i32>,
    pub duration_ms: u64,
    pub finished_at: SystemTime,
    pub final_tail: Vec<RingLine>,
    /// `next_offset` at the moment of demotion. Lets `truncated_before`
    /// be computed for tombstone reads.
    pub next_offset_at_exit: u64,
    /// Total bytes the process ever wrote (monotonic, partial-inclusive),
    /// snapshotted from the live ring at demotion. The reported output size
    /// survives the tombstone transition — a terminal handle reports the
    /// same truthful count a final live peek would have.
    pub output_bytes: u64,
    /// If a kill was attempted before this terminal state was reached,
    /// these record the last attempt that landed.
    pub kill_signal_sent: Option<KillSignal>,
    pub kill_attempted_at: Option<SystemTime>,
}

/// Enum that makes invalid handle states unrepresentable: a live handle
/// has a ring and no exit code; a tombstoned handle has neither.
#[derive(Debug)]
pub enum HandleState {
    Live(LiveData),
    Tombstoned(Tombstone),
}

impl HandleState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, HandleState::Tombstoned(_))
    }

    /// True when the handle's process is still alive — i.e. status is
    /// `running` or `kill_pending_kernel`. Both share `Live` representation;
    /// the `kill_pending_kernel` distinction is made by inspecting the
    /// handle's `kill_attempt` field.
    pub fn is_live(&self) -> bool {
        matches!(self, HandleState::Live(_))
    }
}

/// Sentinel value published on the exit watch channel.
///
/// `Exited` covers both `FinalCause::Exited` and `FinalCause::Killed` —
/// the watch channel is a "the handle reached a terminal state" signal,
/// not a cause discriminator. Callers re-read `handle.state()` for the
/// authoritative cause.
///
/// `WaiterPanicked` is the panic-guard sentinel — see [`ExitWatchPanicGuard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitState {
    Exited,
    WaiterPanicked,
}

/// Resource-lifetime proof, independent from process lifecycle or output completeness.
/// Success means the owned child wait succeeded, all present reader tasks returned
/// normally (dropping their pipes), and command scratch was removed or absent.
/// A handled read error can lose output but still release the reader's resources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaiterSettlement {
    Pending,
    Settled,
    Unverified(String),
}

/// A bash handle: identity + lifecycle state + watch-channel for exit notification.
///
/// The handle is owned by exactly one `ResourceScopeKeyHandles` registry entry.
/// `state` is `RwLock<Arc<HandleState>>` (ADR-002; `Handle` in
/// `specs/bash/bash.allium`) so peek and wait readers can clone a stable
/// snapshot without holding the outer lock while they shape responses.
/// Writers hold the outer lock for write to swap the `Arc`.
// `handle_id` and `work_scope` mirror the Allium `Handle` entity's
// field names; renaming them to satisfy clippy's struct-name-prefix lint
// would diverge from the spec.
#[allow(clippy::struct_field_names)]
pub struct Handle {
    pub controller_scope: ResourceScopeKey,
    pub handle_id: HandleId,
    pub launch_identity: BashLaunchIdentity,
    pub creator_conversation_id: String,
    pub authority: ResourceAuthority,
    pub cmd: String,
    /// Optional human-readable annotation supplied at run-time. Echoed on
    /// every response carrying the handle and on each `live_handles[]`
    /// entry of the cap-reached error. See REQ-BASH-002 / REQ-BASH-010 and
    /// the `Handle.label` field in `bash.allium`.
    pub label: Option<String>,
    /// Canonical working directory captured at spawn time.
    pub working_dir: std::path::PathBuf,
    pub started_at: SystemTime,
    /// The current handle state. Always written through
    /// [`Self::transition_to_terminal`].
    state: Arc<RwLock<Arc<HandleState>>>,
    lifecycle_epoch: std::sync::Mutex<Option<Arc<AtomicU64>>>,
    /// Kill-attempt bookkeeping for `kill_pending_kernel` semantics.
    /// Separate from `LiveData` so recording an attempt does not require
    /// swapping the `Arc<HandleState>` (and therefore does not invalidate
    /// reader snapshots of the ring).
    kill_attempt: RwLock<Option<KillAttempt>>,
    /// Watch channel: `None` until a terminal transition publishes
    /// `Some(ExitState::*)`. Late subscribers see the most recent value
    /// (per `tokio::sync::watch` semantics).
    exit_signal: watch::Sender<Option<ExitState>>,
    exit_observer: watch::Receiver<Option<ExitState>>,
    /// Aggregate proof from the one waiter responsible for this exact handle.
    waiter_settlement: watch::Sender<WaiterSettlement>,
    waiter_settlement_producer:
        std::sync::Mutex<Option<super::operations::WaiterSettlementProducer>>,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handle")
            .field("controller_scope", &self.controller_scope)
            .field("handle_id", &self.handle_id)
            .field("launch_identity", &self.launch_identity)
            .field("cmd", &self.cmd)
            .field("label", &self.label)
            .field("working_dir", &self.working_dir)
            .field("started_at", &self.started_at)
            .finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
fn successful_group_signal_outcome(
    pgid: i32,
    resume_result: libc::c_long,
    resume_error: Option<std::io::Error>,
) -> Result<Option<i32>, std::io::Error> {
    match resume_error {
        None if resume_result == 0 => Ok(Some(pgid)),
        Some(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(Some(pgid)),
        Some(error) => Err(std::io::Error::other(format!(
            "group signal succeeded but incarnation-bound resume failed: {error}"
        ))),
        None => Err(std::io::Error::other(
            "group signal succeeded but incarnation-bound resume failed without an OS error",
        )),
    }
}

#[cfg(target_os = "linux")]
struct PidfdGuard {
    pidfd: libc::c_int,
    stopped: bool,
}

#[cfg(target_os = "linux")]
impl Drop for PidfdGuard {
    fn drop(&mut self) {
        unsafe {
            if self.stopped {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    self.pidfd,
                    libc::SIGCONT,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                );
            }
            libc::close(self.pidfd);
        }
    }
}

#[must_use]
pub fn exact_stop_supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *SUPPORTED.get_or_init(|| {
            let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, std::process::id(), 0) };
            if pidfd < 0 {
                return false;
            }
            let Ok(pidfd) = libc::c_int::try_from(pidfd) else {
                return false;
            };
            let signal_admitted = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    pidfd,
                    0,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            } == 0;
            let supported = signal_admitted
                && libc::id_t::try_from(pidfd).is_ok_and(|pidfd_id| {
                    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
                    let status = unsafe {
                        libc::waitid(
                            libc::P_PIDFD,
                            pidfd_id,
                            info.as_mut_ptr(),
                            libc::WSTOPPED | libc::WNOHANG,
                        )
                    };
                    status == 0
                        || std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
                });
            unsafe {
                libc::close(pidfd);
            }
            supported
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

impl Handle {
    /// Construct a fresh live handle for a freshly spawned child.
    ///
    /// `pgid` and `pid` are recorded; the ring is created at the
    /// configured `RING_BUFFER_BYTES` cap. `label` is optional metadata
    /// supplied by the agent on the run call (REQ-BASH-002).
    // pgid/pid mirror the `Handle` entity field names from `bash.allium`;
    // renaming for clippy's similar-names lint would diverge from the spec.
    #[allow(clippy::too_many_arguments, clippy::similar_names)]
    #[must_use]
    pub fn new_live(
        controller_scope: ResourceScopeKey,
        handle_id: HandleId,
        cmd: String,
        label: Option<String>,
        working_dir: std::path::PathBuf,
        pgid: i32,
        pid: u32,
        ring_bytes_cap: usize,
    ) -> Arc<Self> {
        Self::new_live_for_actor(
            controller_scope,
            handle_id,
            "system".to_string(),
            ResourceAuthority::Work,
            cmd,
            label,
            working_dir,
            pgid,
            pid,
            ring_bytes_cap,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::similar_names)]
    #[must_use]
    pub fn new_live_for_actor(
        controller_scope: ResourceScopeKey,
        handle_id: HandleId,
        creator_conversation_id: String,
        authority: ResourceAuthority,
        cmd: String,
        label: Option<String>,
        working_dir: std::path::PathBuf,
        pgid: i32,
        pid: u32,
        ring_bytes_cap: usize,
    ) -> Arc<Self> {
        Self::new_live_for_actor_with_owner(
            controller_scope,
            handle_id,
            creator_conversation_id,
            authority,
            cmd,
            label,
            working_dir,
            pgid,
            pid,
            ring_bytes_cap,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::similar_names)]
    #[must_use]
    pub fn new_live_for_actor_with_owner(
        controller_scope: ResourceScopeKey,
        handle_id: HandleId,
        creator_conversation_id: String,
        authority: ResourceAuthority,
        cmd: String,
        label: Option<String>,
        working_dir: std::path::PathBuf,
        pgid: i32,
        pid: u32,
        ring_bytes_cap: usize,
    ) -> Arc<Self> {
        Self::new_live_for_actor_with_owner_and_launch_identity(
            controller_scope,
            handle_id,
            Self::synthetic_launch_identity(pid),
            creator_conversation_id,
            authority,
            cmd,
            label,
            working_dir,
            pgid,
            pid,
            ring_bytes_cap,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::similar_names)]
    #[must_use]
    pub fn new_live_for_actor_with_owner_and_launch_identity(
        controller_scope: ResourceScopeKey,
        handle_id: HandleId,
        launch_identity: BashLaunchIdentity,
        creator_conversation_id: String,
        authority: ResourceAuthority,
        cmd: String,
        label: Option<String>,
        working_dir: std::path::PathBuf,
        pgid: i32,
        pid: u32,
        ring_bytes_cap: usize,
    ) -> Arc<Self> {
        let live = LiveData {
            pgid,
            pid,
            ring: Mutex::new(RingBuffer::new(ring_bytes_cap)),
        };
        let (tx, rx) = watch::channel::<Option<ExitState>>(None);
        let (settlement_tx, settlement_producer) = super::operations::waiter_settlement_channel();
        Arc::new(Self {
            controller_scope,
            handle_id,
            launch_identity,
            creator_conversation_id,
            authority,
            cmd,
            label,
            working_dir,
            started_at: SystemTime::now(),
            state: Arc::new(RwLock::new(Arc::new(HandleState::Live(live)))),
            lifecycle_epoch: std::sync::Mutex::new(None),
            kill_attempt: RwLock::new(None),
            exit_signal: tx,
            exit_observer: rx,
            waiter_settlement: settlement_tx,
            waiter_settlement_producer: std::sync::Mutex::new(Some(settlement_producer)),
        })
    }

    fn synthetic_launch_identity(pid: u32) -> BashLaunchIdentity {
        BashLaunchIdentity {
            process: current_process_identity(pid)
                .unwrap_or(ProcessIdentity { pid, start_time: 0 }),
            launch_uuid: format!("synthetic-{}", uuid::Uuid::new_v4()),
        }
    }

    pub(crate) fn bind_lifecycle_epoch(&self, epoch: &Arc<AtomicU64>) {
        *self
            .lifecycle_epoch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(epoch.clone());
    }

    pub(crate) fn clear_lifecycle_epoch(&self) {
        *self
            .lifecycle_epoch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Snapshot the current state. Cloning the `Arc` is cheap; callers
    /// can release the outer lock before doing real work.
    pub async fn state(&self) -> Arc<HandleState> {
        self.state.read().await.clone()
    }

    /// Read the handle's most recent kill attempt, if any. `Some` iff
    /// the handle is in `kill_pending_kernel` (status-wise) — i.e. the
    /// kill response timer has fired but the process has not yet exited.
    /// Cleared back to `None` on terminal transition (see
    /// [`Self::transition_to_terminal`]).
    pub async fn kill_attempt(&self) -> Option<KillAttempt> {
        *self.kill_attempt.read().await
    }

    #[must_use]
    pub fn stable_resource_identity(&self) -> String {
        format!(
            "handle:{}:launch:{}",
            self.handle_id,
            self.launch_identity.stable_identity()
        )
    }

    /// Receiver for the exit watch. Each `wait`/`run` call clones a fresh
    /// receiver from this method so late subscribers still observe the most
    /// recent terminal transition (`tokio::sync::watch` semantics; ADR-002).
    pub fn exit_observer(&self) -> watch::Receiver<Option<ExitState>> {
        self.exit_observer.clone()
    }

    /// Record that a kill response timer fired without observing exit.
    /// Mutates only `kill_attempt`; the `state` remains `Live`. If the
    /// handle is already terminal at the moment of the call (the waiter
    /// beat the timer), this is a no-op and returns `false`.
    ///
    /// Lock ordering: takes the `state` read-lock first to test for the
    /// terminal-state regression case, then the `kill_attempt` write-lock.
    /// Documented order: state-then-attempt.
    pub async fn mark_kill_pending_kernel(
        &self,
        signal: KillSignal,
        attempted_at: SystemTime,
    ) -> bool {
        // First check we're not racing a late terminal transition.
        let state_guard = self.state.read().await;
        if state_guard.is_terminal() {
            tracing::debug!(
                handle_id = %self.handle_id,
                "kill timer fired after handle reached terminal state — \
                 mark_kill_pending_kernel is a no-op"
            );
            return false;
        }
        // We hold the state read-lock while writing the attempt slot —
        // ensures no concurrent transition_to_terminal writer can demote
        // us in between (transition_to_terminal takes state.write()).
        let mut attempt = self.kill_attempt.write().await;
        *attempt = Some(KillAttempt {
            signal_sent: signal,
            attempted_at,
        });
        drop(attempt);
        drop(state_guard);
        true
    }

    /// THE single helper through which every Live -> Tombstoned transition
    /// passes. Holds the outer `state` write-lock; refuses to regress from
    /// a terminal state.
    ///
    /// Returns `true` iff the handle was newly transitioned to terminal
    /// (i.e. it was previously Live). Returns `false` if the handle was
    /// already terminal — in that case the caller's late event (typically
    /// the kill response timer firing AFTER the waiter task already
    /// demoted) is dropped on the floor, which is the correct behavior
    /// per `bash.allium`'s @guidance on `HandleProcessExited`.
    ///
    /// Caller responsibility: after this returns `true`, call
    /// [`Self::publish_exit`] with `ExitState::Exited`. The two-step
    /// (state swap, then signal) is intentional: late subscribers wake
    /// on the signal and re-read state, observing the new value.
    pub async fn transition_to_terminal(
        &self,
        cause: FinalCause,
        duration: std::time::Duration,
        finished_at: SystemTime,
        tombstone_tail_lines: usize,
    ) -> bool {
        let mut guard = self.state.write().await;
        match guard.as_ref() {
            HandleState::Tombstoned(_) => {
                tracing::debug!(
                    handle_id = %self.handle_id,
                    "transition_to_terminal: handle already terminal — ignoring late event"
                );
                false
            }
            HandleState::Live(live) => {
                // Snapshot the ring under its mutex. We hold the outer
                // state write-lock, so no other writer can swap the Arc;
                // readers may hold older Arc clones but their ring
                // snapshots are independent of ours.
                let ring = live.ring.lock().await;
                let final_tail = ring.snapshot_tail(tombstone_tail_lines);
                let next_offset_at_exit = ring.next_offset();
                let output_bytes = ring.output_bytes();
                drop(ring);

                // Pull the most recent kill attempt (if any) — Copy type,
                // so deref-the-guard is sufficient.
                let attempt = *self.kill_attempt.read().await;
                let kill_signal_sent = attempt.map(|k| k.signal_sent);
                let kill_attempted_at = attempt.map(|k| k.attempted_at);

                let (exit_code, signal_number) = match &cause {
                    FinalCause::Exited { exit_code } => (*exit_code, None),
                    FinalCause::Killed {
                        exit_code,
                        signal_number,
                    } => (*exit_code, *signal_number),
                };
                let tomb = Tombstone {
                    final_cause: cause,
                    exit_code,
                    signal_number,
                    duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                    finished_at,
                    final_tail,
                    next_offset_at_exit,
                    output_bytes,
                    kill_signal_sent,
                    kill_attempted_at,
                };
                *guard = Arc::new(HandleState::Tombstoned(tomb));
                if let Some(epoch) = self
                    .lifecycle_epoch
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                {
                    epoch.fetch_add(1, Ordering::SeqCst);
                }
                true
            }
        }
    }

    /// Publish the exit sentinel on the watch channel. Call AFTER
    /// `transition_to_terminal` so the state is observable when waiters
    /// wake. Idempotent — a second send overwrites the first, but
    /// `Option<ExitState>` only has terminal variants past `None` so
    /// the practical effect is no different.
    pub fn publish_exit(&self, state: ExitState) {
        let _ = self.exit_signal.send(Some(state));
    }

    /// Subscribe to the late-subscription-safe aggregate waiter settlement witness.
    pub fn subscribe_waiter_settlement(&self) -> watch::Receiver<WaiterSettlement> {
        self.waiter_settlement.subscribe()
    }

    /// Transfer the exact handle's sole success producer to its waiter.
    /// No Arc clone can claim a replacement, even after the producer is dropped.
    pub(super) fn take_waiter_settlement_producer(
        &self,
    ) -> Option<super::operations::WaiterSettlementProducer> {
        self.waiter_settlement_producer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Fail closed. An armed panic guard may replace a prior success, but
    /// failures are terminal and can never be overwritten by success.
    pub(super) fn unverify_waiter(&self, reason: impl Into<String>) {
        self.waiter_settlement.send_if_modified(|state| {
            if matches!(*state, WaiterSettlement::Unverified(_)) {
                false
            } else {
                *state = WaiterSettlement::Unverified(reason.into());
                true
            }
        });
    }

    /// Return the live `LiveData`'s pgid if the handle is currently live
    /// (running or `kill_pending_kernel`). Used by the shutdown kill-tree
    /// pass and the hard-delete cascade.
    pub async fn live_pgid(&self) -> Option<i32> {
        match self.state.read().await.as_ref() {
            HandleState::Live(live) => Some(live.pgid),
            HandleState::Tombstoned(_) => None,
        }
    }

    /// Signal the exact live leader incarnation through a kernel-owned PID handle.
    ///
    /// A raw PID or PGID can be reused after the waiter reaps the leader. Linux
    /// `pidfd` first stops the captured incarnation and observes that exact stopped
    /// state without reaping it before the numeric group signal is delivered. Unsupported Unix
    /// platforms fail closed rather than signaling a potentially reused number.
    ///
    /// # Errors
    ///
    /// Returns an OS error when opening or signaling the exact process incarnation,
    /// signaling its process group, or closing the kernel-owned PID handle fails.
    #[cfg_attr(target_os = "linux", allow(clippy::too_many_lines))]
    #[cfg(target_os = "linux")]
    pub async fn signal_live_incarnation(
        &self,
        signal: i32,
    ) -> Result<Option<i32>, std::io::Error> {
        let state = self.state.read().await;
        let HandleState::Live(live) = state.as_ref() else {
            return Ok(None);
        };
        let pid =
            i32::try_from(live.pid).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if pidfd < 0 {
            let error = std::io::Error::last_os_error();
            return if error.raw_os_error() == Some(libc::ESRCH) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let pidfd = libc::c_int::try_from(pidfd)
            .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        let mut pidfd = PidfdGuard {
            pidfd,
            stopped: false,
        };
        if current_process_identity(live.pid) != Some(self.launch_identity.process) {
            return Ok(None);
        }
        let stopped = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd.pidfd,
                libc::SIGSTOP,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        let result = if stopped != 0 {
            Err(std::io::Error::last_os_error())
        } else {
            pidfd.stopped = true;
            let pidfd_id = libc::id_t::try_from(pidfd.pidfd)
                .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
            let deadline =
                phoenix_time::timer::Instant::now() + std::time::Duration::from_millis(500);
            loop {
                let mut stop_state = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
                let observed = unsafe {
                    libc::waitid(
                        libc::P_PIDFD,
                        pidfd_id,
                        stop_state.as_mut_ptr(),
                        libc::WSTOPPED | libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                    )
                };
                if observed != 0 {
                    let error = std::io::Error::last_os_error();
                    break if error.raw_os_error() == Some(libc::ECHILD) {
                        Ok(None)
                    } else {
                        Err(error)
                    };
                }
                let stop_state = unsafe { stop_state.assume_init() };
                if unsafe { stop_state.si_pid() } != 0 {
                    break if stop_state.si_code == libc::CLD_STOPPED
                        && unsafe { stop_state.si_status() } == libc::SIGSTOP
                    {
                        let rc = unsafe { libc::kill(-live.pgid, signal) };
                        let signal_error = (rc != 0).then(std::io::Error::last_os_error);
                        let resumed = unsafe {
                            libc::syscall(
                                libc::SYS_pidfd_send_signal,
                                pidfd.pidfd,
                                libc::SIGCONT,
                                std::ptr::null::<libc::siginfo_t>(),
                                0,
                            )
                        };
                        if resumed == 0 {
                            pidfd.stopped = false;
                        }
                        if let Some(error) = signal_error {
                            Err(error)
                        } else {
                            successful_group_signal_outcome(
                                live.pgid,
                                resumed,
                                (resumed != 0).then(std::io::Error::last_os_error),
                            )
                        }
                    } else {
                        Ok(None)
                    };
                }
                if phoenix_time::timer::Instant::now() >= deadline {
                    let resumed = unsafe {
                        libc::syscall(
                            libc::SYS_pidfd_send_signal,
                            pidfd,
                            libc::SIGCONT,
                            std::ptr::null::<libc::siginfo_t>(),
                            0,
                        )
                    };
                    break if resumed == 0 {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "process incarnation did not reach stopped state before deadline",
                        ))
                    } else {
                        Err(std::io::Error::other(format!(
                            "stop observation timed out and incarnation-bound resume failed: {}",
                            std::io::Error::last_os_error()
                        )))
                    };
                }
                phoenix_time::timer::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        result
    }

    /// # Errors
    ///
    /// Always returns [`std::io::ErrorKind::Unsupported`] because this platform
    /// has no incarnation-bound signaling primitive.
    #[cfg(all(unix, not(target_os = "linux")))]
    pub async fn signal_live_incarnation(
        &self,
        _signal: i32,
    ) -> Result<Option<i32>, std::io::Error> {
        std::future::ready(Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "incarnation-bound process signaling is unavailable",
        )))
        .await
    }

    /// Return the live `LiveData`'s native pid if the handle is currently
    /// live. Used by the hard-delete cascade's structured report — the
    /// pid is informational (the kill targets the pgid) but operators
    /// reading the WARN log want both numbers.
    pub async fn live_pid(&self) -> Option<u32> {
        match self.state.read().await.as_ref() {
            HandleState::Live(live) => Some(live.pid),
            HandleState::Tombstoned(_) => None,
        }
    }

    /// True iff the handle is currently in `kill_pending_kernel` — a kill
    /// was recorded but the process has not yet exited. Used by the
    /// hard-delete cascade to populate `kill_pending_kernel_pids` in the
    /// orphan-orientation log fields.
    pub async fn is_kill_pending_kernel(&self) -> bool {
        let state = self.state.read().await;
        if !matches!(state.as_ref(), HandleState::Live(_)) {
            return false;
        }
        drop(state);
        self.kill_attempt.read().await.is_some()
    }
}

/// Drop guard that publishes `ExitState::WaiterPanicked` if the waiter
/// task panics before disarming. Without this, a panic in the waiter would
/// leave the watch channel at `None` forever and any `wait` caller would
/// hang on `changed().await`.
///
/// Use:
/// ```ignore
/// let guard = ExitWatchPanicGuard::new(handle.clone());
/// // ... do work that might panic ...
/// guard.disarm();
/// ```
#[must_use = "ExitWatchPanicGuard publishes a sentinel on drop unless disarmed"]
pub struct ExitWatchPanicGuard {
    handle: Option<Arc<Handle>>,
}

impl ExitWatchPanicGuard {
    pub fn new(handle: Arc<Handle>) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    /// Disarm the guard — call after the waiter task has successfully
    /// published its terminal state. After disarm, `Drop` is a no-op.
    pub fn disarm(mut self) {
        self.handle = None;
    }
}

impl Drop for ExitWatchPanicGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            tracing::error!(
                handle_id = %handle.handle_id,
                "bash waiter task dropped without disarm — publishing WaiterPanicked"
            );
            let _ = handle.exit_signal.send(Some(ExitState::WaiterPanicked));
            handle.unverify_waiter("waiter task panicked or was cancelled");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn scope(id: &str) -> ResourceScopeKey {
        ResourceScopeKey::Work(phoenix_core::work_scope::WorkScopeId::parse(id).unwrap())
    }

    fn live_handle() -> Arc<Handle> {
        Handle::new_live(
            scope("conv-1"),
            HandleId::new("b-1"),
            "echo hi".into(),
            None,
            std::path::PathBuf::from("/tmp"),
            12345,
            12345,
            super::super::ring::RING_BUFFER_BYTES,
        )
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn successful_group_signal_ignores_resume_esrch() {
        let outcome = successful_group_signal_outcome(
            42,
            -1,
            Some(std::io::Error::from_raw_os_error(libc::ESRCH)),
        )
        .unwrap();
        assert_eq!(outcome, Some(42));
    }

    #[tokio::test]
    async fn transition_to_terminal_sets_tombstone_and_returns_true() {
        let h = live_handle();
        let did_transition = h
            .transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                Duration::from_millis(42),
                SystemTime::UNIX_EPOCH + Duration::from_secs(42),
                TOMBSTONE_TAIL_LINES,
            )
            .await;
        assert!(did_transition);
        let state = h.state().await;
        match state.as_ref() {
            HandleState::Tombstoned(t) => {
                assert_eq!(t.exit_code, Some(0));
                assert_eq!(t.duration_ms, 42);
                assert!(matches!(t.final_cause, FinalCause::Exited { .. }));
                assert_eq!(
                    t.finished_at,
                    SystemTime::UNIX_EPOCH + Duration::from_secs(42)
                );
            }
            HandleState::Live(_) => panic!("expected tombstone"),
        }
    }

    #[tokio::test]
    async fn tombstone_carries_final_output_bytes() {
        let h = live_handle();
        // Write some output (a complete line + an un-newlined partial) before exit.
        {
            let state = h.state().await;
            let HandleState::Live(live) = state.as_ref() else {
                panic!("expected live");
            };
            let mut ring = live.ring.lock().await;
            ring.append(b"hello\nworld"); // 6 + 5 = 11 bytes, no trailing nl
        }
        assert!(
            h.transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                Duration::from_millis(3),
                SystemTime::UNIX_EPOCH + Duration::from_secs(3),
                TOMBSTONE_TAIL_LINES,
            )
            .await
        );
        let state = h.state().await;
        match state.as_ref() {
            HandleState::Tombstoned(t) => {
                // Partial-inclusive: the unterminated "world" bytes count.
                assert_eq!(t.output_bytes, 11);
            }
            HandleState::Live(_) => panic!("expected tombstone"),
        }
    }

    #[tokio::test]
    async fn transition_to_terminal_refuses_regression_from_terminal() {
        let h = live_handle();
        // First transition to Exited.
        assert!(
            h.transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                Duration::from_millis(10),
                SystemTime::UNIX_EPOCH + Duration::from_secs(10),
                TOMBSTONE_TAIL_LINES,
            )
            .await
        );

        // A "late kill response timer" race would attempt to write
        // FinalCause::Killed back over the terminal state. The helper
        // must refuse.
        let did_overwrite = h
            .transition_to_terminal(
                FinalCause::Killed {
                    exit_code: None,
                    signal_number: Some(15),
                },
                Duration::from_millis(99),
                SystemTime::UNIX_EPOCH + Duration::from_secs(99),
                TOMBSTONE_TAIL_LINES,
            )
            .await;
        assert!(
            !did_overwrite,
            "transition_to_terminal must not overwrite an already-terminal state"
        );
        let state = h.state().await;
        match state.as_ref() {
            HandleState::Tombstoned(t) => {
                // Original cause preserved.
                assert!(matches!(t.final_cause, FinalCause::Exited { .. }));
                assert_eq!(t.exit_code, Some(0));
                assert_eq!(t.duration_ms, 10);
            }
            HandleState::Live(_) => panic!("expected tombstone"),
        }
    }

    #[tokio::test]
    async fn transition_to_terminal_refuses_regression_to_kill_pending_kernel() {
        // The exact race the spec @guidance calls out: waiter task already
        // wrote Tombstone(Exited); the kill response timer expires AFTER
        // and tries to mark kill_pending_kernel via mark_kill_pending_kernel.
        // The helper must refuse — the terminal state must not regress.
        let h = live_handle();
        assert!(
            h.transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                Duration::from_millis(10),
                SystemTime::UNIX_EPOCH + Duration::from_secs(10),
                TOMBSTONE_TAIL_LINES,
            )
            .await
        );
        let did_mark = h
            .mark_kill_pending_kernel(KillSignal::Term, SystemTime::now())
            .await;
        assert!(
            !did_mark,
            "mark_kill_pending_kernel must not regress a terminal handle"
        );
        // No KillAttempt was recorded.
        assert!(h.kill_attempt().await.is_none());
    }

    #[tokio::test]
    async fn transition_to_terminal_killed_records_signal_number() {
        let h = live_handle();
        let did_transition = h
            .transition_to_terminal(
                FinalCause::Killed {
                    exit_code: None,
                    signal_number: Some(9),
                },
                Duration::from_millis(5),
                SystemTime::UNIX_EPOCH + Duration::from_secs(5),
                TOMBSTONE_TAIL_LINES,
            )
            .await;
        assert!(did_transition);
        let state = h.state().await;
        match state.as_ref() {
            HandleState::Tombstoned(t) => {
                assert!(matches!(t.final_cause, FinalCause::Killed { .. }));
                assert_eq!(t.signal_number, Some(9));
                assert_eq!(t.exit_code, None);
            }
            HandleState::Live(_) => panic!("expected tombstone"),
        }
    }

    #[tokio::test]
    async fn mark_kill_pending_kernel_records_attempt_on_live_handle() {
        let h = live_handle();
        let now = SystemTime::now();
        let did_mark = h.mark_kill_pending_kernel(KillSignal::Term, now).await;
        assert!(did_mark);
        let attempt = h.kill_attempt().await.expect("attempt recorded");
        assert_eq!(attempt.signal_sent, KillSignal::Term);
        assert_eq!(attempt.attempted_at, now);
        // Handle is still Live (status: kill_pending_kernel).
        assert!(h.state().await.is_live());
    }

    #[tokio::test]
    async fn transition_after_kill_pending_kernel_carries_kill_metadata_into_tombstone() {
        let h = live_handle();
        let attempted = SystemTime::now();
        assert!(
            h.mark_kill_pending_kernel(KillSignal::Term, attempted)
                .await
        );
        // Now the late-arriving exit fires.
        assert!(
            h.transition_to_terminal(
                FinalCause::Killed {
                    exit_code: None,
                    signal_number: Some(15),
                },
                Duration::from_millis(50),
                SystemTime::UNIX_EPOCH + Duration::from_secs(50),
                TOMBSTONE_TAIL_LINES,
            )
            .await
        );
        let state = h.state().await;
        match state.as_ref() {
            HandleState::Tombstoned(t) => {
                assert_eq!(t.kill_signal_sent, Some(KillSignal::Term));
                assert_eq!(t.kill_attempted_at, Some(attempted));
                assert_eq!(t.signal_number, Some(15));
            }
            HandleState::Live(_) => panic!("expected tombstone"),
        }
    }

    #[tokio::test]
    async fn panic_guard_publishes_waiter_panicked_on_drop_without_disarm() {
        let h = live_handle();
        let mut rx = h.exit_observer();
        // Initial value is None.
        assert_eq!(*rx.borrow(), None);

        {
            // Construct and immediately drop without disarm — simulates
            // a waiter task panicking mid-flight.
            let _guard = ExitWatchPanicGuard::new(h.clone());
        }

        // The drop must have published WaiterPanicked.
        rx.changed().await.unwrap();
        assert_eq!(*rx.borrow(), Some(ExitState::WaiterPanicked));
    }

    #[tokio::test]
    async fn panic_guard_disarm_does_not_publish() {
        let h = live_handle();
        let mut rx = h.exit_observer();
        {
            let guard = ExitWatchPanicGuard::new(h.clone());
            guard.disarm();
        }
        // changed() with a tiny timeout should NOT see anything.
        let did_change = phoenix_time::timer::timeout(Duration::from_millis(50), rx.changed())
            .await
            .is_ok();
        assert!(
            !did_change,
            "panic guard disarm must not publish a value on drop"
        );
        assert_eq!(*rx.borrow(), None);
    }

    #[tokio::test]
    async fn publish_exit_after_transition_wakes_waiters() {
        let h = live_handle();
        let mut rx = h.exit_observer();

        let waiter = tokio::spawn(async move {
            rx.changed().await.unwrap();
            *rx.borrow()
        });

        // Real flow: transition, then publish.
        assert!(
            h.transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                Duration::from_millis(1),
                SystemTime::UNIX_EPOCH + Duration::from_secs(1),
                TOMBSTONE_TAIL_LINES,
            )
            .await
        );
        h.publish_exit(ExitState::Exited);

        let observed = waiter.await.unwrap();
        assert_eq!(observed, Some(ExitState::Exited));
    }
}
