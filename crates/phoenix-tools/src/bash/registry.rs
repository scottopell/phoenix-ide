//! In-memory bash handle registry.
//!
//! REQ-BASH-005 (per-`ResourceScopeKey` cap), REQ-BASH-006 (in-memory tombstones,
//! no `SQLite` shadow store), REQ-BASH-014 / REQ-BASH-WS-001 / REQ-BASH-WS-002
//! (per-`ResourceScopeKey` registry — a continuation chain on one worktree shares
//! its handle table because it resolves to the same `ResourceScopeKey`).
//!
//! Lifetime: registries live in process memory only. A Phoenix restart
//! drops them and any handles they hold; agents see `handle_not_found` on
//! a previously-known handle (matching the spec's "handles do NOT survive
//! Phoenix restart" guarantee).
//!
//! Lock ordering for cap enforcement and spawn (consumed by `BashTool::run`):
//! acquire the registry's `RwLock<HashMap>` for read, then the
//! `ResourceScopeKey`'s `RwLock<ResourceScopeKeyHandles>` for write. The per-scope lock
//! holds for the duration of cap-check + handle insert to prevent two
//! concurrent spawns from both observing `count == cap - 1` and racing past
//! the cap.

use phoenix_core::work_scope::EffectiveResourceAccess;
use phoenix_time::SystemTime;
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Arc,
};

use phoenix_core::work_scope::ResourceScopeKey;
use thiserror::Error;
use tokio::sync::{watch, Notify, RwLock};

use super::handle::{BashLaunchIdentity, Handle, HandleId, HandleState};
use super::ring::RING_BUFFER_BYTES;

mod native_retirement;
pub use native_retirement::{
    NativeBashRetirement, NativeBashRetirementError, NativeBashRetirementOutcome,
};

/// Per-`ResourceScopeKey` cap on `running` handles (REQ-BASH-005:
/// `LIVE_HANDLE_CAP`).
pub const LIVE_HANDLE_CAP: usize = 8;

/// Errors surfaced by the registry. `BashTool` translates these into the
/// stable error envelope on the agent's response.
#[derive(Debug, Error)]
pub enum BashHandleError {
    /// REQ-BASH-005: spawn rejected because the work scope has hit
    /// `LIVE_HANDLE_CAP` live handles.
    #[error("this work scope has reached the cap of {cap} live bash handles")]
    HandleCapReached {
        cap: usize,
        live_handles: Vec<LiveHandleSummary>,
    },
    #[error(
        "bash launch admission is closed: owner teardown, controller retirement, or an unverified prior launch; do not automatically retry"
    )]
    SpawnFenced,
}

/// Summary of a live handle for the cap-rejection response (REQ-BASH-005).
#[derive(Debug, Clone)]
pub struct LiveHandleSummary {
    pub handle: HandleId,
    pub cmd: String,
    pub label: Option<String>,
    pub age_seconds: u64,
}

/// Identity needed to attribute one live handle's process group in shared
/// resource-observation projections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveHandleProcessGroup {
    pub work_scope: ResourceScopeKey,
    pub control_scope: ResourceScopeKey,
    pub handle_id: HandleId,
    pub launch_identity: BashLaunchIdentity,
    pub pgid: i32,
}

impl LiveHandleProcessGroup {
    #[must_use]
    pub fn stable_resource_identity(&self) -> String {
        format!(
            "handle:{}:launch:{}",
            self.handle_id,
            self.launch_identity.stable_identity()
        )
    }
}

#[derive(Debug, Clone)]
pub struct LiveHandleSnapshot {
    pub groups: Vec<LiveHandleProcessGroup>,
    pub lifecycle_epochs: HashMap<ResourceScopeKey, Option<u64>>,
}

#[derive(Debug, Clone)]
pub struct RegisteredHandle {
    pub owner: ResourceScopeKey,
    pub handle: Arc<Handle>,
}

#[derive(Debug, Default)]
struct SpawnAdmission {
    /// Reservations not yet represented by a registered live handle.
    capacity_reservations: AtomicUsize,
    /// All reservations, including registered launches whose gate is unsettled.
    pending: AtomicUsize,
    settled: Arc<Notify>,
    unverified_launch: AtomicBool,
}

#[derive(Debug)]
pub struct SpawnReservation {
    owner: ResourceScopeKey,
    handle_id: HandleId,
    registered: bool,
    settled: bool,
    launched: bool,
    admission: Arc<SpawnAdmission>,
    controller_admission: Option<Arc<SpawnAdmission>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BashTeardownGeneration(u64);

#[derive(Debug)]
pub struct BashTeardownFence {
    work_scope: ResourceScopeKey,
    entry: Arc<RwLock<ResourceScopeKeyHandles>>,
    generation: BashTeardownGeneration,
}

impl BashTeardownFence {
    #[cfg(feature = "test-support")]
    pub async fn is_current(&self) -> bool {
        let table = self.entry.read().await;
        table.teardown_started && table.teardown_generation == self.generation.0
    }

    #[must_use]
    pub fn generation(&self) -> BashTeardownGeneration {
        self.generation
    }

    pub async fn scope_uncertainty(&self) -> Option<BashScopeUncertainty> {
        self.entry
            .read()
            .await
            .admission
            .unverified_launch
            .load(Ordering::Acquire)
            .then_some(BashScopeUncertainty::UnregisteredLaunch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BashRetirementTarget {
    pub handle_id: HandleId,
    pub launch_identity: BashLaunchIdentity,
    pub pgid: i32,
    pub pid: Option<u32>,
    pub kill_pending_kernel: bool,
}

impl BashRetirementTarget {
    #[must_use]
    pub fn stable_resource_identity(&self) -> String {
        format!(
            "handle:{}:launch:{}",
            self.handle_id,
            self.launch_identity.stable_identity()
        )
    }
}

#[derive(Debug)]
pub struct BashRetirementPermit {
    pub work_scope: ResourceScopeKey,
    pub exact_process_groups: Vec<BashRetirementTarget>,
    generation: BashTeardownGeneration,
    had_handles: bool,
    entry: Arc<RwLock<ResourceScopeKeyHandles>>,
    global_index: Arc<RwLock<HashMap<HandleId, RegisteredHandle>>>,
    removed_handles: Vec<Arc<Handle>>,
}

impl BashRetirementPermit {
    /// Prepares one exact original handle without signaling, spawning, or changing its fence.
    ///
    /// Call this before source admission, passing the original operation's absolute deadline,
    /// not a renewed budget. Live PID/PGID checks prevent the public inventory projection from
    /// substituting another group. An exited handle requires the separate absence-proof path.
    /// Retain this permit in custody; rollback is valid only before any owned work is entered.
    /// Preparation is not entry or permission to repeat an effect. The caller must supervise
    /// the transferred work even if its source-admission future is subsequently canceled.
    ///
    /// # Errors
    /// Returns [`BashRetirementPreparationError::TargetMismatch`] unless the selected target
    /// uniquely matches the captured inventory and handle identity. Returns
    /// [`BashRetirementPreparationError::DeadlineExpired`] when the original deadline expires
    /// before verification completes.
    pub async fn prepare_target(
        &self,
        selected: &BashRetirementTarget,
        deadline: phoenix_time::timer::Instant,
    ) -> Result<PreparedBashRetirement, BashRetirementPreparationError> {
        let matching_targets = self
            .exact_process_groups
            .iter()
            .filter(|target| target.handle_id == selected.handle_id)
            .collect::<Vec<_>>();
        let [matching_target] = matching_targets.as_slice() else {
            return Err(BashRetirementPreparationError::TargetMismatch);
        };
        if **matching_target != *selected {
            return Err(BashRetirementPreparationError::TargetMismatch);
        }
        let matching_handles = self
            .removed_handles
            .iter()
            .filter(|handle| {
                handle.handle_id == selected.handle_id
                    && handle.launch_identity == selected.launch_identity
            })
            .collect::<Vec<_>>();
        if matching_handles.len() != 1 {
            return Err(BashRetirementPreparationError::TargetMismatch);
        }
        let handle = matching_handles[0];
        if phoenix_time::timer::Instant::now() >= deadline {
            return Err(BashRetirementPreparationError::DeadlineExpired);
        }
        let actual = phoenix_time::timer::timeout_at(deadline, async {
            (handle.live_pgid().await, handle.live_pid().await)
        })
        .await
        .map_err(|_| BashRetirementPreparationError::DeadlineExpired)?;
        if phoenix_time::timer::Instant::now() >= deadline {
            return Err(BashRetirementPreparationError::DeadlineExpired);
        }
        if actual != (Some(selected.pgid), selected.pid) {
            return Err(BashRetirementPreparationError::TargetMismatch);
        }
        Ok(PreparedBashRetirement {
            entry: Arc::clone(&self.entry),
            handle: Arc::clone(handle),
            generation: self.generation,
            target: selected.clone(),
            deadline,
            global_index: Arc::clone(&self.global_index),
            work_scope: self.work_scope.clone(),
        })
    }

    #[must_use]
    pub fn generation(&self) -> BashTeardownGeneration {
        self.generation
    }

    fn into_removed_handles(self) -> Vec<Arc<Handle>> {
        self.removed_handles
    }
}

/// Inert owned work for one original handle. Dropping unentered work does not signal or reopen
/// the fence. This is not a DB/source authorization token or a substitute for external supervision.
#[must_use]
#[derive(Debug)]
pub struct PreparedBashRetirement {
    entry: Arc<RwLock<ResourceScopeKeyHandles>>,
    global_index: Arc<RwLock<HashMap<HandleId, RegisteredHandle>>>,
    work_scope: ResourceScopeKey,
    handle: Arc<Handle>,
    generation: BashTeardownGeneration,
    target: BashRetirementTarget,
    deadline: phoenix_time::timer::Instant,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BashRetirementPreparationError {
    #[error("selected bash retirement target is not unique and exact in the original permit")]
    TargetMismatch,
    #[error("original bash retirement deadline expired during preparation")]
    DeadlineExpired,
}

impl PreparedBashRetirement {
    /// Signals and verifies only the captured target under the caller's absolute deadline.
    /// No aggregate lifecycle event is emitted.
    pub async fn complete(self) -> BashRetirementOutcome {
        self.complete_with(
            |handle| async move {
                #[cfg(unix)]
                {
                    handle
                        .signal_live_incarnation(libc::SIGKILL)
                        .await
                        .map(|_| ())
                }
                #[cfg(not(unix))]
                {
                    let _ = handle;
                    Err(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "exact bash retirement is unsupported on this host",
                    ))
                }
            },
            |target| std::future::ready(retirement_target_has_live_member(&target)),
        )
        .await
    }

    async fn complete_with<S, SFut, V, VFut>(self, signal: S, verify: V) -> BashRetirementOutcome
    where
        S: FnOnce(Arc<Handle>) -> SFut,
        SFut: std::future::Future<Output = std::io::Result<()>>,
        V: FnOnce(BashRetirementTarget) -> VFut,
        VFut: std::future::Future<Output = std::io::Result<bool>>,
    {
        let mut report = CascadeBashReport {
            teardown_generation: Some(self.generation),
            ..CascadeBashReport::default()
        };
        record_retirement_target_in_report(&mut report, &self.target);
        let result = phoenix_time::timer::timeout_at(self.deadline, async {
            let table = self.entry.write().await;
            if !table.teardown_started || table.teardown_generation != self.generation.0 {
                return Err(RetirementTargetFailure::StaleGeneration);
            }
            if table.admission.unverified_launch.load(Ordering::Acquire) {
                report.scope_uncertainty = Some(BashScopeUncertainty::UnregisteredLaunch);
            }
            if phoenix_time::timer::Instant::now() >= self.deadline {
                return Err(RetirementTargetFailure::DeadlineExpired);
            }
            if let Err(error) = signal(Arc::clone(&self.handle)).await {
                report
                    .kill_failures
                    .push((self.target.pgid, error.to_string()));
                return Err(RetirementTargetFailure::Failed);
            }
            let observed = verify(self.target.clone()).await;
            if phoenix_time::timer::Instant::now() >= self.deadline {
                return Err(RetirementTargetFailure::DeadlineExpired);
            }
            match observed {
                Ok(false) => Ok(()),
                Ok(true) => {
                    report.kill_failures.push((
                        self.target.pgid,
                        "exact process group remains live after retirement".into(),
                    ));
                    Err(RetirementTargetFailure::Failed)
                }
                Err(error) => {
                    report
                        .kill_failures
                        .push((self.target.pgid, error.to_string()));
                    Err(RetirementTargetFailure::Failed)
                }
            }
        })
        .await;
        match result {
            Ok(Ok(())) => BashRetirementOutcome::Retired(report),
            Ok(Err(RetirementTargetFailure::StaleGeneration)) => {
                BashRetirementOutcome::StaleGeneration(report)
            }
            Ok(Err(RetirementTargetFailure::Failed)) => {
                BashRetirementOutcome::AbsenceVerified(report)
            }
            Ok(Err(RetirementTargetFailure::DeadlineExpired)) | Err(_) => {
                report.kill_failures.push((
                    self.target.pgid,
                    "exact target retirement deadline expired; absence unverified".into(),
                ));
                BashRetirementOutcome::AbsenceVerified(report)
            }
        }
    }
}

enum RetirementTargetFailure {
    StaleGeneration,
    Failed,
    DeadlineExpired,
}

fn retirement_target_has_live_member(target: &BashRetirementTarget) -> std::io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        linux_retirement_target_has_live_member(target)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let rc = unsafe { libc::kill(-target.pgid, 0) };
        if rc == 0 {
            Ok(true)
        } else {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                Ok(false)
            } else {
                Err(error)
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = target;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "exact bash absence observation is unsupported on this host",
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BashRetirementOutcome {
    Retired(CascadeBashReport),
    AbsenceVerified(CascadeBashReport),
    StaleGeneration(CascadeBashReport),
}

impl BashRetirementOutcome {
    #[must_use]
    pub fn report(&self) -> &CascadeBashReport {
        match self {
            Self::Retired(report)
            | Self::AbsenceVerified(report)
            | Self::StaleGeneration(report) => report,
        }
    }

    #[must_use]
    pub fn into_report(self) -> CascadeBashReport {
        match self {
            Self::Retired(report) | Self::AbsenceVerified(report) => report,
            Self::StaleGeneration(report) => {
                tracing::warn!(generation = ?report.teardown_generation, "bash retirement did not run: stale generation");
                report
            }
        }
    }
}

impl SpawnReservation {
    #[must_use]
    pub fn handle_id(&self) -> &HandleId {
        &self.handle_id
    }
}

impl SpawnReservation {
    pub(super) fn mark_launched(&mut self) {
        self.launched = true;
    }

    /// Publish a launched child's missing registration before bounded settlement.
    /// The reservation continues to count as pending until custody is settled.
    pub fn mark_unregistered(&mut self) {
        self.launched = true;
        self.mark_uncertain();
    }

    fn mark_uncertain(&self) {
        self.admission
            .unverified_launch
            .store(true, Ordering::Release);
        if let Some(controller) = &self.controller_admission {
            controller.unverified_launch.store(true, Ordering::Release);
        }
    }

    fn settle(&mut self) {
        if !self.settled {
            self.settled = true;
            if !self.registered {
                self.admission
                    .capacity_reservations
                    .fetch_sub(1, Ordering::AcqRel);
            }
            self.admission.pending.fetch_sub(1, Ordering::AcqRel);
            self.admission.settled.notify_waiters();
            if let Some(controller) = &self.controller_admission {
                controller.pending.fetch_sub(1, Ordering::AcqRel);
                controller.settled.notify_waiters();
            }
        }
    }
}

impl Drop for SpawnReservation {
    fn drop(&mut self) {
        if self.launched && !self.registered {
            self.mark_uncertain();
            tracing::warn!(handle = %self.handle_id, "bash launch was not registered; descendant cleanup remains unverified");
        }
        self.settle();
    }
}

/// Per-owner handle table. Tracks live handles (for cap enforcement and owner-local
/// inventory) and tombstones (so peek/wait/kill on an exited handle still resolves
/// until the owner is hard-deleted with no inheritor or Phoenix restarts).
///
/// The unified `handles` map covers both live and tombstoned entries; the
/// discrimination is made by inspecting the handle's `HandleState`. This keeps the
/// lookup path single-source — a handle that transitions from `Live` to
/// `Tombstoned` is the SAME `Arc<Handle>` (its `state` field swaps), and lookup
/// never has to "follow" between two maps.
#[derive(Debug, Default)]
pub struct ResourceScopeKeyHandles {
    /// All handles owned by this work scope, by id. Live and tombstoned alike.
    handles: HashMap<HandleId, Arc<Handle>>,
    /// Once teardown begins, no new spawn reservation may commit for this owner.
    teardown_started: bool,
    /// Cancellation-safe admission count and teardown notification.
    admission: Arc<SpawnAdmission>,
    lifecycle_epoch: Arc<AtomicU64>,
    /// Monotonic identity of the lifecycle request that most recently fenced admission.
    teardown_generation: u64,
    controller_retirement: Option<watch::Receiver<Option<CascadeBashReport>>>,
}

impl ResourceScopeKeyHandles {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Look up a handle by id (live or tombstoned).
    #[must_use]
    pub fn get(&self, id: &HandleId) -> Option<Arc<Handle>> {
        self.handles.get(id).cloned()
    }

    /// All currently registered handles.
    pub fn all(&self) -> impl Iterator<Item = &Arc<Handle>> {
        self.handles.values()
    }

    /// Number of live handles (status: `running` or `kill_pending_kernel`).
    /// Both share the `Live` representation; tombstoned handles do not count.
    ///
    /// Async because counting requires reading each handle's state lock.
    pub async fn live_count(&self) -> usize {
        let mut n = 0;
        for h in self.handles.values() {
            if h.state().await.is_live() {
                n += 1;
            }
        }
        n
    }

    pub async fn live_count_for_actor(&self, actor: &EffectiveResourceAccess) -> usize {
        let mut n = 0;
        for h in self.handles.values() {
            if actor.can_control(&h.creator_conversation_id, h.authority)
                && h.state().await.is_live()
            {
                n += 1;
            }
        }
        n
    }

    /// Compute the live-handle summary used for cap-rejection responses.
    pub async fn live_summary(&self) -> Vec<LiveHandleSummary> {
        let mut out = Vec::new();
        let now = SystemTime::now();
        for h in self.handles.values() {
            if h.state().await.is_live() {
                let age_seconds = now.duration_since(h.started_at).map_or(0, |d| d.as_secs());
                out.push(LiveHandleSummary {
                    handle: h.handle_id.clone(),
                    cmd: h.cmd.clone(),
                    label: h.label.clone(),
                    age_seconds,
                });
            }
        }
        out
    }

    pub async fn live_summary_for_actor(
        &self,
        actor: &EffectiveResourceAccess,
    ) -> Vec<LiveHandleSummary> {
        let mut out = Vec::new();
        let now = SystemTime::now();
        for h in self.handles.values() {
            if actor.can_control(&h.creator_conversation_id, h.authority)
                && h.state().await.is_live()
            {
                out.push(LiveHandleSummary {
                    handle: h.handle_id.clone(),
                    cmd: h.cmd.clone(),
                    label: h.label.clone(),
                    age_seconds: now
                        .duration_since(h.started_at)
                        .map(|duration| duration.as_secs())
                        .unwrap_or(0),
                });
            }
        }
        out
    }

    /// Insert a freshly constructed live handle. Caller is responsible
    /// for cap enforcement via [`Self::check_cap`] BEFORE constructing
    /// the OS process. Returns the inserted handle for chaining.
    pub fn insert(&mut self, handle: Arc<Handle>) -> Arc<Handle> {
        handle.bind_lifecycle_epoch(&self.lifecycle_epoch);
        if let Some(replaced) = self
            .handles
            .insert(handle.handle_id.clone(), handle.clone())
        {
            replaced.clear_lifecycle_epoch();
        }
        self.lifecycle_epoch.fetch_add(1, Ordering::SeqCst);
        handle
    }

    /// Remove a handle entirely (live or tombstoned). Granular complement
    /// to `BashHandleRegistry::remove`; not currently used by the
    /// hard-delete cascade (which removes the whole `ResourceScopeKey` table) but
    /// kept on the API surface for surgical removal flows.
    pub fn remove(&mut self, id: &HandleId) -> Option<Arc<Handle>> {
        let removed = self.handles.remove(id);
        self.record_removal(removed.as_ref());
        removed
    }

    fn record_removal(&self, removed: Option<&Arc<Handle>>) {
        if let Some(handle) = removed {
            handle.clear_lifecycle_epoch();
            self.lifecycle_epoch.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub fn remove_for_actor(&mut self, actor: &EffectiveResourceAccess) -> Vec<Arc<Handle>> {
        let ids: Vec<_> = self
            .handles
            .iter()
            .filter(|(_, handle)| {
                actor.can_control(&handle.creator_conversation_id, handle.authority)
            })
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter().filter_map(|id| self.remove(&id)).collect()
    }

    pub fn remove_restricted_created_by(&mut self, conversation_id: &str) -> Vec<Arc<Handle>> {
        let ids: Vec<_> = self
            .handles
            .iter()
            .filter(|(_, handle)| {
                handle.creator_conversation_id == conversation_id
                    && handle.authority == phoenix_core::work_scope::ResourceAuthority::Restricted
            })
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter().filter_map(|id| self.remove(&id)).collect()
    }

    fn take_all(&mut self) -> Vec<Arc<Handle>> {
        let removed: Vec<_> = self.handles.drain().map(|(_, handle)| handle).collect();
        for handle in &removed {
            handle.clear_lifecycle_epoch();
        }
        if !removed.is_empty() {
            self.lifecycle_epoch.fetch_add(1, Ordering::SeqCst);
        }
        removed
    }

    /// REQ-BASH-005: enforce the cap before allocating a new handle id /
    /// spawning a process.
    ///
    /// # Errors
    /// Returns [`BashHandleError::HandleCapReached`] (populated with the
    /// current live-handle summary so the agent can decide what to kill or
    /// wait on) when the cap is reached.
    pub async fn check_cap(&self, cap: usize) -> Result<(), BashHandleError> {
        if self.live_count().await >= cap {
            Err(BashHandleError::HandleCapReached {
                cap,
                live_handles: self.live_summary().await,
            })
        } else {
            Ok(())
        }
    }
}

/// Signal published when a bash handle in a `ResourceScopeKey` changes state
/// (spawned, transitioned to terminal, or killed). Mirrors the browser
/// `BrowserSessionLifecycleEvent` shape: it carries only the affected
/// `ResourceScopeKey`, leaving inventory assembly and conversation routing to the
/// runtime's work-scope bridge. State transitions only — NOT per output line
/// (REQ-WSUI-007).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BashLifecyclePhase {
    Spawned,
    KillPendingKernel,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BashTerminalEffect {
    InventoryOnly,
    InventoryAndBranchReconcile,
}

#[derive(Debug, Clone)]
pub struct BashLifecycleEvent {
    pub owner: ResourceScopeKey,
    pub handle_id: Option<HandleId>,
    pub phase: BashLifecyclePhase,
    pub cause: Option<crate::bash::handle::FinalCause>,
    pub terminal_effect: Option<BashTerminalEffect>,
}

/// Sink the registry publishes [`BashLifecycleEvent`]s into. A bounded `mpsc`
/// keeps the registry decoupled from per-conversation routing (the runtime
/// owns that). `None` for tool-level tests that don't care about the push
/// path.
pub type BashLifecycleSink = tokio::sync::mpsc::UnboundedSender<BashLifecycleEvent>;

#[cfg(feature = "test-support")]
#[derive(Debug, Clone)]
pub struct BashAdmissionProbe {
    pub scope: ResourceScopeKey,
    pub reserved: Arc<tokio::sync::Semaphore>,
    pub release: Arc<tokio::sync::Semaphore>,
    pub sealed: Arc<tokio::sync::Semaphore>,
}

/// Top-level registry: maps `ResourceScopeKey` -> per-`ResourceScopeKey` handle table.
///
/// One registry instance per Phoenix process. Owned by the runtime layer
/// and reached by tools through `ToolContext::bash_handles()`. Keying by
/// durable work-scope identity (rather than `conversation_id`) is what lets a
/// continuation chain share its handle table (REQ-BASH-WS-001).
#[derive(Debug, Default)]
pub struct BashHandleRegistry {
    #[cfg(feature = "test-support")]
    admission_probe: std::sync::Mutex<Option<BashAdmissionProbe>>,
    inner: RwLock<HashMap<ResourceScopeKey, Arc<RwLock<ResourceScopeKeyHandles>>>>,
    handles_by_id: Arc<RwLock<HashMap<HandleId, RegisteredHandle>>>,
    /// Per-handle ring byte cap. Defaults to [`RING_BUFFER_BYTES`]; tests
    /// override to small values to exercise eviction.
    ring_bytes_cap: usize,
    /// Per-`ResourceScopeKey` live-handle cap. Defaults to [`LIVE_HANDLE_CAP`];
    /// tests override to small values to exercise rejection.
    live_handle_cap: usize,
    /// Optional sink for bash state-transition signals (spawn / terminal /
    /// kill). Populated by `RuntimeManager::new` so transitions flow into the
    /// work-scope push bridge; `None` for tool-level tests. Mirrors
    /// `BrowserSessionManager::lifecycle_sink`.
    lifecycle_sink: Option<BashLifecycleSink>,
}

impl BashHandleRegistry {
    /// Sets the probe used to coordinate admission in tests.
    ///
    /// # Panics
    ///
    /// Panics if the admission probe mutex is poisoned.
    #[cfg(feature = "test-support")]
    pub fn set_admission_probe(&self, probe: BashAdmissionProbe) {
        *self.admission_probe.lock().unwrap() = Some(probe);
    }

    #[cfg(feature = "test-support")]
    pub(crate) async fn probe_reserved(&self, scope: &ResourceScopeKey) {
        let probe = self
            .admission_probe
            .lock()
            .unwrap()
            .as_ref()
            .filter(|p| &p.scope == scope)
            .cloned();
        if let Some(probe) = probe {
            probe.reserved.add_permits(1);
            probe.release.acquire().await.unwrap().forget();
        }
    }

    /// Create a registry with default caps and no lifecycle sink.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
            handles_by_id: Arc::new(RwLock::new(HashMap::new())),
            ring_bytes_cap: RING_BUFFER_BYTES,
            live_handle_cap: LIVE_HANDLE_CAP,
            lifecycle_sink: None,
            #[cfg(feature = "test-support")]
            admission_probe: std::sync::Mutex::new(None),
        }
    }

    /// Create a registry that publishes bash state-transition signals into
    /// `sink`. The runtime wires this to the work-scope push bridge, which
    /// resolves the scope's conversation and broadcasts a `ResourceScopeKeyUpdate`.
    /// Mirrors `BrowserSessionManager::with_lifecycle_sink`.
    #[must_use]
    pub fn with_lifecycle_sink(sink: Option<BashLifecycleSink>) -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
            handles_by_id: Arc::new(RwLock::new(HashMap::new())),
            ring_bytes_cap: RING_BUFFER_BYTES,
            live_handle_cap: LIVE_HANDLE_CAP,
            lifecycle_sink: sink,
            #[cfg(feature = "test-support")]
            admission_probe: std::sync::Mutex::new(None),
        }
    }

    /// Test-only: build a registry with custom caps.
    #[cfg(test)]
    #[must_use]
    pub fn with_caps(ring_bytes_cap: usize, live_handle_cap: usize) -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
            handles_by_id: Arc::new(RwLock::new(HashMap::new())),
            ring_bytes_cap,
            live_handle_cap,
            lifecycle_sink: None,
            #[cfg(feature = "test-support")]
            admission_probe: std::sync::Mutex::new(None),
        }
    }

    /// Publish a bash state-transition signal for `work_scope` if a sink is
    /// wired. Best-effort: a dropped receiver / closed channel is logged at
    /// `debug` (capability gap) and does not affect handle correctness.
    /// Mirrors `BrowserSessionManager::emit_lifecycle`.
    pub fn emit_lifecycle(
        &self,
        owner: &ResourceScopeKey,
        handle_id: Option<HandleId>,
        phase: BashLifecyclePhase,
        cause: Option<&crate::bash::handle::FinalCause>,
        terminal_effect: Option<BashTerminalEffect>,
    ) {
        let Some(sink) = self.lifecycle_sink.as_ref() else {
            return;
        };
        let handle_id_for_log = handle_id.as_ref().map(|id| id.as_str().to_string());
        let event = BashLifecycleEvent {
            owner: owner.clone(),
            handle_id,
            phase,
            cause: cause.cloned(),
            terminal_effect,
        };
        if let Err(e) = sink.send(event) {
            tracing::debug!(
                owner = %owner,
                phase = ?phase,
                cause = ?cause,
                handle_id = handle_id_for_log.as_deref(),
                terminal_effect = ?terminal_effect,
                error = %e,
                "dropping bash lifecycle event — sink closed"
            );
        }
    }

    /// Clone the lifecycle sink, if any. Used to hand the sink to the
    /// detached waiter task so the transition-to-terminal edge (which fires
    /// off-thread, long after the spawning tool call returns) can emit.
    #[must_use]
    pub fn lifecycle_sink(&self) -> Option<BashLifecycleSink> {
        self.lifecycle_sink.clone()
    }

    /// Configured ring byte cap for live handles in this registry.
    pub fn ring_bytes_cap(&self) -> usize {
        self.ring_bytes_cap
    }

    /// Configured live-handle cap.
    pub fn live_handle_cap(&self) -> usize {
        self.live_handle_cap
    }

    fn allocate_handle_id() -> HandleId {
        HandleId::new(format!("b-{}", uuid::Uuid::new_v4()))
    }

    /// Get-or-create the per-`ResourceScopeKey` handle table. Matches the
    /// `BrowserSessionManager::get_session` pattern — returns the same
    /// `Arc<RwLock<ResourceScopeKeyHandles>>` for repeated calls with the
    /// same `ResourceScopeKey`, so a continuation chain on one worktree shares
    /// one table (REQ-BASH-WS-001).
    pub async fn get_or_create(
        &self,
        work_scope: &ResourceScopeKey,
    ) -> Arc<RwLock<ResourceScopeKeyHandles>> {
        // Fast path: read-lock and return existing entry.
        {
            let map = self.inner.read().await;
            if let Some(entry) = map.get(work_scope) {
                return entry.clone();
            }
        }
        // Slow path: write-lock to create. Re-check under the lock to
        // avoid clobbering a concurrent creator.
        let mut map = self.inner.write().await;
        if let Some(entry) = map.get(work_scope) {
            return entry.clone();
        }
        let entry = Arc::new(RwLock::new(ResourceScopeKeyHandles::new()));
        map.insert(work_scope.clone(), entry.clone());
        entry
    }
    /// Look up a `ResourceScopeKey`'s handle table **without creating one**.
    ///
    /// Read-only counterpart to [`Self::get_or_create`], for observability
    /// surfaces (the work-scope inventory endpoint) that must reflect the
    /// registry as-is and must not allocate a table for a scope that has
    /// never spawned a bash handle.
    pub async fn get_existing(
        &self,
        work_scope: &ResourceScopeKey,
    ) -> Option<Arc<RwLock<ResourceScopeKeyHandles>>> {
        self.inner.read().await.get(work_scope).cloned()
    }

    /// Reserves one owner-local live-handle slot and an opaque global handle id.
    ///
    /// # Errors
    /// Returns [`BashHandleError::SpawnFenced`] after owner teardown begins, or
    /// [`BashHandleError::HandleCapReached`] when live and pending spawns fill the cap.
    pub async fn reserve_spawn(
        &self,
        owner: &ResourceScopeKey,
    ) -> Result<SpawnReservation, BashHandleError> {
        self.reserve_spawn_for_controller(owner, owner).await
    }

    /// Acquires owner capacity and, for an explicitly targeted inline child,
    /// controller custody before process creation. The returned reservation owns
    /// both leases through gated registration and payload release.
    ///
    /// # Errors
    /// Returns [`BashHandleError::SpawnFenced`] when either admission gate is
    /// closed, or [`BashHandleError::HandleCapReached`] when the owner is full.
    pub async fn reserve_spawn_for_controller(
        &self,
        owner: &ResourceScopeKey,
        controller: &ResourceScopeKey,
    ) -> Result<SpawnReservation, BashHandleError> {
        let entry = self.get_or_create(owner).await;
        let controller_entry = if matches!(owner, ResourceScopeKey::Work(_))
            && matches!(controller, ResourceScopeKey::Unattached(_))
        {
            Some(self.get_or_create(controller).await)
        } else {
            None
        };
        let controller_table = match &controller_entry {
            Some(entry) => Some(entry.write().await),
            None => None,
        };
        if controller_table.as_ref().is_some_and(|table| {
            table.controller_retirement.is_some()
                || table.teardown_started
                || table.admission.unverified_launch.load(Ordering::Acquire)
        }) {
            return Err(BashHandleError::SpawnFenced);
        }
        let handles = entry.write().await;
        if handles.teardown_started
            || handles.controller_retirement.is_some()
            || handles.admission.unverified_launch.load(Ordering::Acquire)
        {
            return Err(BashHandleError::SpawnFenced);
        }
        if handles.live_count().await
            + handles
                .admission
                .capacity_reservations
                .load(Ordering::Acquire)
            >= self.live_handle_cap
        {
            return Err(BashHandleError::HandleCapReached {
                cap: self.live_handle_cap,
                live_handles: handles.live_summary().await,
            });
        }
        handles.admission.pending.fetch_add(1, Ordering::AcqRel);
        handles
            .admission
            .capacity_reservations
            .fetch_add(1, Ordering::AcqRel);
        let controller_admission = controller_table.as_ref().map(|table| {
            table.admission.pending.fetch_add(1, Ordering::AcqRel);
            table.admission.clone()
        });
        Ok(SpawnReservation {
            owner: owner.clone(),
            handle_id: Self::allocate_handle_id(),
            registered: false,
            settled: false,
            launched: false,
            admission: handles.admission.clone(),
            controller_admission,
        })
    }

    /// Commits an admitted spawn into its owner table and global lookup index.
    ///
    /// # Errors
    /// Returns [`BashHandleError::SpawnFenced`] if the owner table disappeared.
    pub async fn commit_spawn(
        &self,
        reservation: &mut SpawnReservation,
        handle: Arc<Handle>,
    ) -> Result<Arc<Handle>, BashHandleError> {
        self.commit_spawn_inner(reservation, handle, true).await
    }

    /// Registers an admitted launch while retaining its pending gate custody lease.
    ///
    /// # Errors
    /// Returns [`BashHandleError::SpawnFenced`] if the owner table disappeared.
    pub async fn commit_spawn_gated(
        &self,
        reservation: &mut SpawnReservation,
        handle: Arc<Handle>,
    ) -> Result<Arc<Handle>, BashHandleError> {
        self.commit_spawn_inner(reservation, handle, false).await
    }

    async fn commit_spawn_inner(
        &self,
        reservation: &mut SpawnReservation,
        handle: Arc<Handle>,
        settle: bool,
    ) -> Result<Arc<Handle>, BashHandleError> {
        let entry = self
            .get_existing(&reservation.owner)
            .await
            .ok_or(BashHandleError::SpawnFenced)?;
        let mut by_id = self.handles_by_id.write().await;
        let mut table = entry.write().await;
        let inserted = table.insert(handle);
        by_id.insert(
            inserted.handle_id.clone(),
            RegisteredHandle {
                owner: reservation.owner.clone(),
                handle: inserted.clone(),
            },
        );
        if !reservation.registered {
            reservation.registered = true;
            reservation
                .admission
                .capacity_reservations
                .fetch_sub(1, Ordering::AcqRel);
        }
        if settle {
            reservation.settle();
        }
        Ok(inserted)
    }

    pub fn abort_spawn(&self, mut reservation: SpawnReservation) {
        reservation.settle();
    }

    /// Reopen admission when the authoritative lifecycle mutation following a
    /// completed cleanup fails and the `WorkScope` therefore remains active.
    pub async fn reopen_spawn_admission(
        &self,
        owner: &ResourceScopeKey,
        generation: BashTeardownGeneration,
    ) -> bool {
        let Some(entry) = self.get_existing(owner).await else {
            return false;
        };
        let mut table = entry.write().await;
        if table.teardown_started && table.teardown_generation == generation.0 {
            table.teardown_started = false;
            true
        } else {
            false
        }
    }

    /// Snapshots process-local live handles controlled by the Global Coordinator.
    pub async fn live_coordinator_handles(&self) -> Vec<Arc<Handle>> {
        let by_id = self.handles_by_id.read().await;
        let mut live = Vec::new();
        for entry in by_id.values() {
            if entry.handle.controller_scope != ResourceScopeKey::Coordinator {
                continue;
            }
            if matches!(&*entry.handle.state().await, HandleState::Live(_)) {
                live.push(entry.handle.clone());
            }
        }
        live.sort_by(|left, right| left.handle_id.0.cmp(&right.handle_id.0));
        live
    }

    pub async fn get_by_id(&self, handle_id: &HandleId) -> Option<RegisteredHandle> {
        self.handles_by_id.read().await.get(handle_id).cloned()
    }

    /// Permanently closes one inline child's controller admission and starts its
    /// detached cleanup without waiting for admitted launches or handles.
    pub async fn begin_unattached_controller_retirement(self: &Arc<Self>, child_id: &str) {
        self.start_unattached_controller_retirement(child_id).await;
    }

    /// Permanently closes one inline child's controller admission and joins its
    /// detached cleanup. Repeated callers share the same result and deadline;
    /// dropping any caller cannot cancel cleanup. Owning tables and handles stay
    /// registered, including when signaling or exit observation fails.
    ///
    /// # Errors
    /// Returns an error if the detached cleanup task cannot publish its result.
    pub async fn retire_unattached_controller(
        self: &Arc<Self>,
        child_id: &str,
    ) -> Result<CascadeBashReport, String> {
        let mut result = self.start_unattached_controller_retirement(child_id).await;
        loop {
            if let Some(report) = result.borrow_and_update().clone() {
                return Ok(report);
            }
            if result.changed().await.is_err() {
                let error = format!(
                    "Bash controller cleanup task ended without an observation: {child_id}"
                );
                tracing::error!(%error);
                return Err(error);
            }
        }
    }

    async fn start_unattached_controller_retirement(
        self: &Arc<Self>,
        child_id: &str,
    ) -> watch::Receiver<Option<CascadeBashReport>> {
        let controller = ResourceScopeKey::Unattached(child_id.to_owned());
        let entry = self.get_or_create(&controller).await;
        {
            let mut table = entry.write().await;
            if let Some(result) = &table.controller_retirement {
                result.clone()
            } else {
                let (sender, receiver) = watch::channel(None);
                table.controller_retirement = Some(receiver.clone());
                let admission = table.admission.clone();
                let registry = self.clone();
                tokio::spawn(async move {
                    let report = registry
                        .retire_controller_handles(controller, admission)
                        .await;
                    sender.send_replace(Some(report));
                });
                receiver
            }
        }
    }

    async fn retire_controller_handles(
        &self,
        controller: ResourceScopeKey,
        admission: Arc<SpawnAdmission>,
    ) -> CascadeBashReport {
        loop {
            let notified = admission.settled.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if admission.pending.load(Ordering::Acquire) == 0 {
                break;
            }
            notified.await;
        }
        let mut report = CascadeBashReport::default();
        if admission.unverified_launch.load(Ordering::Acquire) {
            report.scope_uncertainty = Some(BashScopeUncertainty::UnregisteredLaunch);
            tracing::warn!(%controller, "Bash controller retirement includes an unverified launch");
        }
        let deadline = phoenix_time::timer::Instant::now()
            + std::time::Duration::from_secs(super::reaper::SHUTDOWN_KILL_GRACE_SECONDS);
        let cleanup = async {
            let handles = {
                let index = self.handles_by_id.read().await;
                let mut handles = Vec::new();
                for registered in index.values() {
                    if phoenix_time::timer::Instant::now() >= deadline {
                        return false;
                    }
                    if registered.handle.controller_scope == controller {
                        handles.push(registered.handle.clone());
                    }
                }
                handles
            };
            let mut live = Vec::new();
            for handle in handles {
                if phoenix_time::timer::Instant::now() >= deadline {
                    return false;
                }
                let targets = snapshot_retirement_targets(std::slice::from_ref(&handle)).await;
                if let Some(target) = targets.into_iter().next() {
                    record_retirement_target_in_report(&mut report, &target);
                    live.push((handle, target.pgid));
                }
            }
            let mut signaled = Vec::new();
            for (handle, pgid) in live {
                if phoenix_time::timer::Instant::now() >= deadline {
                    return false;
                }
                #[cfg(unix)]
                let signal_result = handle.signal_live_incarnation(libc::SIGKILL).await;
                #[cfg(not(unix))]
                let signal_result = Err::<Option<i32>, _>(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "incarnation-bound process signaling is unavailable",
                ));
                match signal_result {
                    Ok(Some(_)) => signaled.push((handle, pgid)),
                    Ok(None) => {
                        if handle.state().await.is_live() {
                            let error = "no signalable incarnation remained; registered handle is still live";
                            tracing::warn!(%controller, handle_id = %handle.handle_id, error);
                            report.kill_failures.push((pgid, error.to_owned()));
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%controller, handle_id = %handle.handle_id, %error,
                            "Bash controller incarnation-bound signal failed; handle retained");
                        report.kill_failures.push((pgid, error.to_string()));
                    }
                }
            }
            for (handle, pgid) in signaled {
                if phoenix_time::timer::Instant::now() >= deadline {
                    return false;
                }
                let mut exit = handle.exit_observer();
                let terminal = matches!(exit.wait_for(Option::is_some).await,
                    Ok(observation) if matches!(&*observation, Some(super::handle::ExitState::Exited)));
                if !terminal {
                    let error = "Bash controller exit observation did not verify terminal state";
                    tracing::warn!(%controller, handle_id = %handle.handle_id, error);
                    report.kill_failures.push((pgid, error.to_owned()));
                }
            }
            true
        };
        if !matches!(
            phoenix_time::timer::timeout_at(deadline, cleanup).await,
            Ok(true)
        ) {
            report
                .scope_uncertainty
                .get_or_insert(BashScopeUncertainty::ControllerCleanupDeadline);
            tracing::warn!(%controller, ?report,
                "Bash controller cleanup deadline elapsed; remaining work unverified and handles retained");
        }
        report
    }

    /// Signals only while the handle remains registered under the same controller scope.
    ///
    /// # Errors
    ///
    /// Returns the incarnation-bound signaling error from the handle.
    pub async fn signal_exact_registered_handle(
        &self,
        handle_id: &HandleId,
        controller_scope: &ResourceScopeKey,
        signal: i32,
    ) -> Result<bool, std::io::Error> {
        let by_id = self.handles_by_id.read().await;
        let Some(registered) = by_id.get(handle_id) else {
            return Ok(false);
        };
        if registered.handle.controller_scope != *controller_scope {
            return Ok(false);
        }
        Ok(registered
            .handle
            .signal_live_incarnation(signal)
            .await?
            .is_some())
    }

    #[doc(hidden)]
    pub async fn register_existing_handle(&self, owner: &ResourceScopeKey, handle: Arc<Handle>) {
        let entry = self.get_or_create(owner).await;
        entry.write().await.insert(handle.clone());
        self.handles_by_id.write().await.insert(
            handle.handle_id.clone(),
            RegisteredHandle {
                owner: owner.clone(),
                handle,
            },
        );
    }

    /// Clone handles across all work scopes for bounded shutdown signaling.
    /// The returned handles retain their incarnation identity without holding
    /// registry locks across signal attempts or exit observation.
    pub(crate) async fn snapshot_handles_for_shutdown(&self) -> Vec<Arc<Handle>> {
        let mut handles = Vec::new();
        let map = self.inner.read().await;
        for entry in map.values() {
            let scope_handles = entry.read().await;
            handles.extend(scope_handles.all().cloned());
        }
        handles
    }

    /// Diagnostic snapshot of live process-group ids across ALL work scopes.
    /// These numbers convey no signaling authority; shutdown uses retained
    /// handles instead. Acquires read locks; callers must NOT hold any
    /// per-scope lock while invoking this.
    pub async fn snapshot_live_pgids(&self) -> Vec<i32> {
        let mut out = Vec::new();
        let map = self.inner.read().await;
        for entry in map.values() {
            let scope_handles = entry.read().await;
            for h in scope_handles.all() {
                if let Some(pgid) = h.live_pgid().await {
                    out.push(pgid);
                }
            }
        }
        out
    }

    /// Snapshot live process groups together with their authoritative scope and
    /// handle identity. Read-only and non-creating.
    pub async fn snapshot_live_process_groups(&self) -> Vec<LiveHandleProcessGroup> {
        self.snapshot_live_process_groups_with_epochs().await.groups
    }

    pub async fn snapshot_lifecycle_epochs(&self) -> HashMap<ResourceScopeKey, Option<u64>> {
        let map = self.inner.read().await;
        let mut epochs = HashMap::new();
        for (owner, entry) in map.iter() {
            let table = entry.read().await;
            epochs.insert(
                owner.clone(),
                Some(table.lifecycle_epoch.load(Ordering::SeqCst)),
            );
        }
        epochs
    }

    pub async fn snapshot_live_process_groups_with_epochs(&self) -> LiveHandleSnapshot {
        let mut groups = Vec::new();
        let mut lifecycle_epochs = HashMap::new();
        let map = self.inner.read().await;
        for (owner, entry) in map.iter() {
            let scope_handles = entry.read().await;
            let epoch_before = scope_handles.lifecycle_epoch.load(Ordering::SeqCst);
            for handle in scope_handles.all() {
                if let Some(pgid) = handle.live_pgid().await {
                    groups.push(LiveHandleProcessGroup {
                        work_scope: owner.clone(),
                        control_scope: handle.controller_scope.clone(),
                        handle_id: handle.handle_id.clone(),
                        launch_identity: handle.launch_identity.clone(),
                        pgid,
                    });
                }
            }
            let epoch_after = scope_handles.lifecycle_epoch.load(Ordering::SeqCst);
            lifecycle_epochs.insert(
                owner.clone(),
                (epoch_before == epoch_after).then_some(epoch_after),
            );
        }
        LiveHandleSnapshot {
            groups,
            lifecycle_epochs,
        }
    }

    pub async fn owner_handles(&self, owner: &ResourceScopeKey) -> Vec<RegisteredHandle> {
        let Some(entry) = self.get_existing(owner).await else {
            return Vec::new();
        };
        let registered = entry
            .read()
            .await
            .all()
            .cloned()
            .map(|handle| RegisteredHandle {
                owner: owner.clone(),
                handle,
            })
            .collect();
        registered
    }

    /// Fences spawn admission and waits for admitted launches to settle,
    /// superseding any earlier teardown generation.
    pub async fn begin_teardown(&self, work_scope: &ResourceScopeKey) -> Option<BashTeardownFence> {
        self.begin_teardown_inner(work_scope, true).await
    }

    /// Acquires a teardown fence only if no teardown already owns admission.
    /// Returns `None` if another owner is fenced, or supersedes this acquisition
    /// while admitted launches settle. Cancellation leaves admission fenced.
    pub async fn try_begin_teardown(
        &self,
        work_scope: &ResourceScopeKey,
    ) -> Option<BashTeardownFence> {
        self.begin_teardown_inner(work_scope, false).await
    }

    async fn begin_teardown_inner(
        &self,
        work_scope: &ResourceScopeKey,
        supersede_existing: bool,
    ) -> Option<BashTeardownFence> {
        let (entry, generation) = {
            let mut tables = self.inner.write().await;
            let entry = tables
                .entry(work_scope.clone())
                .or_insert_with(|| Arc::new(RwLock::new(ResourceScopeKeyHandles::new())))
                .clone();
            let mut table = entry.write().await;
            if table.teardown_started && !supersede_existing {
                return None;
            }
            table.teardown_generation = table.teardown_generation.wrapping_add(1);
            table.teardown_started = true;
            let generation = BashTeardownGeneration(table.teardown_generation);
            drop(table);
            (entry, generation)
        };
        #[cfg(feature = "test-support")]
        if let Some(probe) = self
            .admission_probe
            .lock()
            .unwrap()
            .as_ref()
            .filter(|p| &p.scope == work_scope)
        {
            probe.sealed.add_permits(1);
        }
        loop {
            let notified = {
                let mut table = entry.write().await;
                if !supersede_existing
                    && (!table.teardown_started || table.teardown_generation != generation.0)
                {
                    return None;
                }
                table.teardown_started = true;
                let mut notified = Box::pin(table.admission.settled.clone().notified_owned());
                notified.as_mut().enable();
                if table.admission.pending.load(Ordering::Acquire) == 0 {
                    return Some(BashTeardownFence {
                        work_scope: work_scope.clone(),
                        entry: entry.clone(),
                        generation,
                    });
                }
                notified
            };
            notified.await;
        }
    }

    /// Seals spawn admission for a scope without starting process retirement.
    pub async fn fence_retirement_admission(&self, work_scope: &ResourceScopeKey) {
        let _ = self.begin_teardown(work_scope).await;
    }

    pub async fn begin_retirement(&self, work_scope: &ResourceScopeKey) -> BashRetirementPermit {
        let Some(fence) = self.begin_teardown(work_scope).await else {
            unreachable!("begin_teardown always installs or reuses a fenced owner table")
        };
        let removed_handles = {
            let mut table = fence.entry.write().await;
            table.take_all()
        };
        self.remove_from_global_index(&removed_handles).await;
        let exact_process_groups = snapshot_retirement_targets(&removed_handles).await;
        BashRetirementPermit {
            work_scope: work_scope.clone(),
            exact_process_groups,
            generation: fence.generation(),
            had_handles: !removed_handles.is_empty(),
            entry: fence.entry,
            global_index: Arc::clone(&self.handles_by_id),
            removed_handles,
        }
    }

    /// Retires handles under the supplied fence without acquiring a newer generation.
    pub async fn complete_teardown(&self, fence: &BashTeardownFence) -> BashRetirementOutcome {
        let removed_handles = {
            let mut table = fence.entry.write().await;
            if !table.teardown_started || table.teardown_generation != fence.generation.0 {
                return BashRetirementOutcome::StaleGeneration(CascadeBashReport {
                    teardown_generation: Some(fence.generation),
                    ..CascadeBashReport::default()
                });
            }
            table.take_all()
        };
        self.remove_from_global_index(&removed_handles).await;
        let exact_process_groups = snapshot_retirement_targets(&removed_handles).await;
        let permit = BashRetirementPermit {
            work_scope: fence.work_scope.clone(),
            exact_process_groups,
            generation: fence.generation,
            had_handles: !removed_handles.is_empty(),
            entry: Arc::clone(&fence.entry),
            global_index: Arc::clone(&self.handles_by_id),
            removed_handles,
        };
        self.complete_retirement_with_policy(&permit, SignalFailurePolicy::Continue)
            .await
    }

    async fn verify_exact_absence(&self, permit: &BashRetirementPermit) -> BashRetirementOutcome {
        let mut report = CascadeBashReport {
            teardown_generation: Some(permit.generation()),
            ..CascadeBashReport::default()
        };
        let table = permit.entry.read().await;
        if table.teardown_started && table.teardown_generation == permit.generation().0 {
            if table.admission.unverified_launch.load(Ordering::Acquire) {
                report.scope_uncertainty = Some(BashScopeUncertainty::UnregisteredLaunch);
            }
            for target in &permit.exact_process_groups {
                record_retirement_target_in_report(&mut report, target);
            }
            #[cfg(unix)]
            for target in &permit.exact_process_groups {
                match retirement_target_has_live_member(target) {
                    Ok(true) => report.kill_failures.push((
                        target.pgid,
                        "exact process group remains live after retirement".to_string(),
                    )),
                    Ok(false) => {}
                    Err(error) => report.kill_failures.push((target.pgid, error.to_string())),
                }
            }
            if !report.kill_failures.is_empty() {
                BashRetirementOutcome::AbsenceVerified(report)
            } else if permit.had_handles {
                BashRetirementOutcome::Retired(report)
            } else {
                BashRetirementOutcome::AbsenceVerified(report)
            }
        } else {
            BashRetirementOutcome::StaleGeneration(report)
        }
    }

    /// Releases an uncommitted exact retirement permit and restores its handles.
    ///
    /// This is only valid before a retirement outcome is durably recorded. It is
    /// used when Close cannot atomically seal the inventory after fencing
    /// admission, so a failed persistence attempt does not silently strand a
    /// still-live process group outside the registry.
    pub async fn cancel_retirement(&self, permit: BashRetirementPermit) {
        let BashRetirementPermit {
            work_scope,
            generation,
            entry,
            removed_handles,
            ..
        } = permit;
        let restored = {
            let mut table = entry.write().await;
            if !table.teardown_started || table.teardown_generation != generation.0 {
                return;
            }
            table.teardown_started = false;
            for handle in &removed_handles {
                table.insert(Arc::clone(handle));
            }
            removed_handles
        };
        let mut by_id = self.handles_by_id.write().await;
        for handle in restored {
            by_id.insert(
                handle.handle_id.clone(),
                RegisteredHandle {
                    owner: work_scope.clone(),
                    handle,
                },
            );
        }
    }

    pub async fn complete_retirement(
        &self,
        permit: &BashRetirementPermit,
    ) -> BashRetirementOutcome {
        self.complete_retirement_with_policy(permit, SignalFailurePolicy::Stop)
            .await
    }

    async fn complete_retirement_with_policy(
        &self,
        permit: &BashRetirementPermit,
        failure_policy: SignalFailurePolicy,
    ) -> BashRetirementOutcome {
        let mut report = CascadeBashReport {
            teardown_generation: Some(permit.generation()),
            ..CascadeBashReport::default()
        };
        {
            let table = permit.entry.write().await;
            if !table.teardown_started || table.teardown_generation != permit.generation().0 {
                return BashRetirementOutcome::StaleGeneration(report);
            }
            for target in &permit.exact_process_groups {
                record_retirement_target_in_report(&mut report, target);
            }
            signal_retirement_handles(
                &permit.removed_handles,
                &mut report,
                failure_policy,
                |handle| async move {
                    #[cfg(unix)]
                    {
                        handle
                            .signal_live_incarnation(libc::SIGKILL)
                            .await
                            .map(|_| ())
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = handle;
                        Ok(())
                    }
                },
            )
            .await;
        }

        let verified = self.verify_exact_absence(permit).await;
        if permit.had_handles {
            self.emit_lifecycle(
                &permit.work_scope,
                None,
                BashLifecyclePhase::Terminal,
                None,
                Some(BashTerminalEffect::InventoryOnly),
            );
        }
        match verified {
            BashRetirementOutcome::Retired(verification) => {
                report.scope_uncertainty = verification.scope_uncertainty;
                report.kill_failures.extend(verification.kill_failures);
                BashRetirementOutcome::Retired(report)
            }
            BashRetirementOutcome::AbsenceVerified(verification) => {
                report.scope_uncertainty = verification.scope_uncertainty;
                report.kill_failures.extend(verification.kill_failures);
                BashRetirementOutcome::AbsenceVerified(report)
            }
            BashRetirementOutcome::StaleGeneration(verification) => {
                report.scope_uncertainty = verification.scope_uncertainty;
                report.kill_failures.extend(verification.kill_failures);
                BashRetirementOutcome::StaleGeneration(report)
            }
        }
    }

    pub async fn remove(
        &self,
        work_scope: &ResourceScopeKey,
    ) -> Option<Arc<RwLock<ResourceScopeKeyHandles>>> {
        let removed_handles = self
            .begin_retirement(work_scope)
            .await
            .into_removed_handles();
        let removed = Arc::new(RwLock::new(ResourceScopeKeyHandles::new()));
        {
            let mut table = removed.write().await;
            for handle in removed_handles {
                table.insert(handle);
            }
        }
        Some(removed)
    }

    async fn remove_from_global_index(&self, handles: &[Arc<Handle>]) {
        let mut by_id = self.handles_by_id.write().await;
        for handle in handles {
            by_id.remove(&handle.handle_id);
        }
    }

    /// Number of work scopes currently tracked. Test/diagnostic only.
    #[cfg(test)]
    pub async fn scope_count(&self) -> usize {
        self.inner.read().await.len()
    }
}

/// Best-effort cascade outcome for the hard-delete orchestrator
/// (REQ-BASH-006). Failure surfaces as a structured record the
/// orchestrator logs at WARN; nothing here is fatal — the conversation
/// row is removed regardless. The orchestrator already knows the
/// `ResourceScopeKey` (it's an argument), so it is not duplicated here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BashScopeUncertainty {
    UnregisteredLaunch,
    /// The shared registered-handle cleanup budget expired before completion.
    ControllerCleanupDeadline,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CascadeBashReport {
    /// Informational pids that were live at snapshot time. One per live handle.
    pub live_handle_pids: Vec<i32>,
    /// Informational pgids that were live at snapshot time. Presence does not
    /// establish successful signaling, descendant absence, or completed reaping.
    pub live_handle_pgids: Vec<i32>,
    /// Subset of live pgids whose handle was in `kill_pending_kernel`
    /// status when the cascade ran (a prior kill had not been observed
    /// to land yet). Surfaced separately because these are the most
    /// likely D-state offenders for an operator chasing orphans.
    pub kill_pending_kernel_pids: Vec<i32>,
    /// Scope-level uncertainty without a process identity or signal authority.
    pub scope_uncertainty: Option<BashScopeUncertainty>,
    /// Process-group signal/verification failures. Successful kills and `ESRCH` are absent.
    pub kill_failures: Vec<(i32, String)>,
    /// Fence identity installed by an owner-level teardown. Absent when the
    /// owner was preserved and only actor-restricted handles were removed.
    pub teardown_generation: Option<BashTeardownGeneration>,
}

impl CascadeBashReport {
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.scope_uncertainty.is_some() || !self.kill_failures.is_empty()
    }
}

/// Run the bash side of the hard-delete cascade for `work_scope`
/// (REQ-BASH-006, REQ-BASH-WS-002). Mirrors the tmux/browser cascades'
/// `(work_scope, inheritor_scope)` signature.
///
/// When `inheritor_scope == Some(work_scope)`, the owner table and its spawn
/// admission remain active. Handles with shared Work authority remain owned by
/// the scope; restricted handles created by the deleted conversation are
/// removed from both indexes and their live process groups are killed.
///
/// Without a same-scope inheritor, teardown atomically:
///
///   1. Fences the owner table against new reservations and waits for admitted
///      spawns to settle.
///   2. Drains all handles from the owner table and global lookup index while
///      retaining the empty fenced table so late spawns remain rejected.
///   3. Snapshots live pgid / pid / `kill_pending_kernel` state across the
///      drained handles.
///   4. Sends `SIGKILL` to each live process group via
///      `kill(-pgid, SIGKILL)` (catches immediate descendants per
///      REQ-BASH-007's setpgid contract).
///
/// The final step satisfies the `KillSignalSentForAllLiveHandles` ensures clause; failures
/// populate `kill_failures` for the orchestrator's WARN log but are not
/// fatal — the spec's policy is "log and continue" (REQ-BED-032).
///
/// SIGKILL rather than SIGTERM: hard-delete deletes the conversation
/// outright, so no agent is left to observe a graceful close. Same
/// rationale as `shutdown_kill_tree` in [`super::reaper`].
pub async fn cascade_bash_on_delete(
    registry: &Arc<BashHandleRegistry>,
    work_scope: &ResourceScopeKey,
    actor: &EffectiveResourceAccess,
    inheritor_scope: Option<&ResourceScopeKey>,
) -> CascadeBashReport {
    if inheritor_scope == Some(work_scope) {
        let Some(entry) = registry.get_existing(work_scope).await else {
            return CascadeBashReport::default();
        };
        let handles = entry
            .write()
            .await
            .remove_restricted_created_by(actor.conversation_id());
        registry.remove_from_global_index(&handles).await;
        let mut report = kill_selected_handles(registry, work_scope, handles).await;
        if entry
            .read()
            .await
            .admission
            .unverified_launch
            .load(Ordering::Acquire)
        {
            report.scope_uncertainty = Some(BashScopeUncertainty::UnregisteredLaunch);
        }
        return report;
    }
    teardown_bash_owner(registry, work_scope).await
}

/// Fence an owner against future Bash spawns, wait for admitted spawns to
/// settle, remove all registered handles, and kill every live process group.
pub async fn teardown_bash_owner(
    registry: &Arc<BashHandleRegistry>,
    work_scope: &ResourceScopeKey,
) -> CascadeBashReport {
    let permit = registry.begin_retirement(work_scope).await;
    registry
        .complete_retirement_with_policy(&permit, SignalFailurePolicy::Continue)
        .await
        .into_report()
}

async fn kill_selected_handles(
    registry: &BashHandleRegistry,
    work_scope: &ResourceScopeKey,
    handles: Vec<Arc<Handle>>,
) -> CascadeBashReport {
    let mut report = CascadeBashReport::default();
    if handles.is_empty() {
        return report;
    }
    for handle in handles {
        if let Some(group_id) = handle.live_pgid().await {
            record_handle_in_report(
                &mut report,
                group_id,
                handle.live_pid().await,
                handle.is_kill_pending_kernel().await,
            );
            #[cfg(unix)]
            {
                let rc = unsafe { libc::kill(-group_id, libc::SIGKILL) };
                if rc != 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() != Some(libc::ESRCH) {
                        report.kill_failures.push((group_id, err.to_string()));
                    }
                }
            }
        }
    }
    registry.emit_lifecycle(
        work_scope,
        None,
        BashLifecyclePhase::Terminal,
        None,
        Some(BashTerminalEffect::InventoryOnly),
    );
    report
}

/// Record one handle's pgid/pid/kill-pending state into the cascade
/// report. Factored out of [`cascade_bash_on_delete`] so the cast-width
/// allow attributes don't pollute the loop body. pgid/pid are spec
/// names from `bash.allium`'s `Handle` entity.
#[allow(clippy::cast_possible_wrap, clippy::similar_names)]
fn record_handle_in_report(
    report: &mut CascadeBashReport,
    pgid: i32,
    pid: Option<u32>,
    kill_pending: bool,
) {
    report.live_handle_pgids.push(pgid);
    if let Some(p) = pid {
        report.live_handle_pids.push(p as i32);
    }
    if kill_pending {
        if let Some(p) = pid {
            report.kill_pending_kernel_pids.push(p as i32);
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_retirement_target_has_live_member(
    target: &BashRetirementTarget,
) -> Result<bool, std::io::Error> {
    linux_process_group_has_live_member(target.pgid)
}

/// Whether process group `pgid` has any member that is actually still
/// running, i.e. present in `/proc` with a state other than zombie (`Z`) or
/// dead (`X`).
///
/// A container `PID 1` (or subreaper) that does not promptly `waitpid` a
/// reparented orphan leaves it as a zombie indefinitely; `kill(-pgid, 0)`
/// alone cannot distinguish that from a genuinely live group, since a zombie
/// still has a process-table entry. This walks `/proc` and checks each
/// member's exact kernel state instead of trusting `kill`'s mere existence
/// signal.
// `pgid`/`pid` are spec names from `bash.allium`'s `Handle` entity; renaming
// for the similar-names lint would diverge from the spec.
#[cfg(target_os = "linux")]
#[allow(clippy::similar_names)]
pub(crate) fn linux_process_group_has_live_member(pgid: i32) -> Result<bool, std::io::Error> {
    let group_exists = unsafe { libc::kill(-pgid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    if !group_exists {
        return Ok(false);
    }
    let mut unreadable_process = false;
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let stat = match std::fs::read(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                unreadable_process = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        let Some((state, member_pgid)) = parse_linux_proc_stat(&stat) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("malformed /proc/{pid}/stat"),
            ));
        };
        if member_pgid == pgid && state != b'Z' && state != b'X' {
            return Ok(true);
        }
    }
    if unreadable_process {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("process group {pgid} still exists but /proc was not fully readable"),
        ));
    }
    Ok(false)
}

#[cfg(target_os = "linux")]
fn parse_linux_proc_stat(stat: &[u8]) -> Option<(u8, i32)> {
    let close = stat.iter().rposition(|byte| *byte == b')')?;
    let mut fields = stat
        .get(close + 1..)?
        .split(u8::is_ascii_whitespace)
        .filter(|field| !field.is_empty());
    let state = *fields.next()?.first()?;
    let pgid = std::str::from_utf8(fields.nth(1)?).ok()?.parse().ok()?;
    Some((state, pgid))
}

fn record_retirement_target_in_report(
    report: &mut CascadeBashReport,
    target: &BashRetirementTarget,
) {
    record_handle_in_report(report, target.pgid, target.pid, target.kill_pending_kernel);
}

#[derive(Clone, Copy)]
enum SignalFailurePolicy {
    Stop,
    Continue,
}

async fn signal_retirement_handles<F, Fut>(
    handles: &[Arc<Handle>],
    report: &mut CascadeBashReport,
    failure_policy: SignalFailurePolicy,
    mut signal: F,
) where
    F: FnMut(Arc<Handle>) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<()>>,
{
    for handle in handles {
        if handle.live_pgid().await.is_none() {
            continue;
        }
        if let Err(error) = signal(Arc::clone(handle)).await {
            report.kill_failures.push((
                i32::try_from(handle.launch_identity.process.pid).unwrap_or(i32::MAX),
                error.to_string(),
            ));
            if matches!(failure_policy, SignalFailurePolicy::Stop) {
                break;
            }
        }
    }
}

async fn snapshot_retirement_targets(handles: &[Arc<Handle>]) -> Vec<BashRetirementTarget> {
    let mut targets = Vec::new();
    for handle in handles {
        let Some(pgid) = handle.live_pgid().await else {
            continue;
        };
        targets.push(BashRetirementTarget {
            handle_id: handle.handle_id.clone(),
            launch_identity: handle.launch_identity.clone(),
            pgid,
            pid: handle.live_pid().await,
            kill_pending_kernel: handle.is_kill_pending_kernel().await,
        });
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bash::handle::{BashLaunchIdentity, FinalCause, Handle};
    use phoenix_core::process_identity::ProcessIdentity;
    use std::time::Duration;

    async fn poll_pending<F: std::future::Future>(future: std::pin::Pin<&mut F>) {
        let mut future = future;
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                future.as_mut().poll(cx).is_pending()
            ))
            .await
        );
    }

    fn controller_handle(controller: &ResourceScopeKey, id: &HandleId, pgid: i32) -> Arc<Handle> {
        Handle::new_live(
            controller.clone(),
            id.clone(),
            "invalid incarnation".into(),
            None,
            std::path::PathBuf::from("/tmp"),
            pgid,
            u32::MAX,
            1024,
        )
    }

    #[tokio::test]
    async fn controller_retirement_joins_late_registration_and_gated_release() {
        let registry = Arc::new(BashHandleRegistry::new());
        let owner = scope("controller-late");
        let controller = ResourceScopeKey::Unattached("late-child".into());
        let mut reservation = registry
            .reserve_spawn_for_controller(&owner, &controller)
            .await
            .unwrap();
        let close = registry.retire_unattached_controller("late-child");
        tokio::pin!(close);
        poll_pending(close.as_mut()).await;
        let entry = registry.get_existing(&controller).await.unwrap();
        let admission = entry.read().await.admission.clone();
        assert!(entry.read().await.controller_retirement.is_some());
        let handle = controller_handle(&controller, reservation.handle_id(), 12345);
        reservation.mark_launched();
        registry
            .commit_spawn_gated(&mut reservation, handle.clone())
            .await
            .unwrap();
        assert_eq!(
            admission.pending.load(Ordering::Acquire),
            1,
            "registration cannot settle gate custody"
        );
        poll_pending(close.as_mut()).await;
        registry.abort_spawn(reservation);
        let report = close.await.unwrap();
        assert_eq!(report.live_handle_pgids, vec![12345]);
        assert_eq!(report.kill_failures.len(), 1);
        assert!(registry.get_by_id(&handle.handle_id).await.is_some());
        assert!(registry
            .get_existing(&owner)
            .await
            .unwrap()
            .read()
            .await
            .get(&handle.handle_id)
            .is_some());
        assert_eq!(
            registry
                .retire_unattached_controller("late-child")
                .await
                .unwrap(),
            report
        );
        assert!(registry.reserve_spawn(&owner).await.is_ok());
    }

    #[tokio::test]
    async fn controller_retirement_isolates_siblings_and_coordinator_across_targets() {
        let registry = Arc::new(BashHandleRegistry::new());
        let controller = ResourceScopeKey::Unattached("selected-child".into());
        for (owner, control, pgid) in [
            (scope("controller-target-a"), controller.clone(), 101),
            (scope("controller-target-b"), controller.clone(), 102),
            (
                scope("controller-target-a"),
                ResourceScopeKey::Unattached("sibling-child".into()),
                103,
            ),
            (
                scope("controller-target-a"),
                ResourceScopeKey::Coordinator,
                104,
            ),
        ] {
            let mut reservation = registry
                .reserve_spawn_for_controller(&owner, &control)
                .await
                .unwrap();
            let handle = controller_handle(&control, reservation.handle_id(), pgid);
            registry
                .commit_spawn(&mut reservation, handle)
                .await
                .unwrap();
        }
        let mut report = registry
            .retire_unattached_controller("selected-child")
            .await
            .unwrap();
        report.live_handle_pgids.sort_unstable();
        assert_eq!(report.live_handle_pgids, vec![101, 102]);
        assert_eq!(report.kill_failures.len(), 2);
        assert_eq!(registry.snapshot_handles_for_shutdown().await.len(), 4);
        assert!(registry
            .reserve_spawn_for_controller(
                &scope("controller-target-b"),
                &ResourceScopeKey::Unattached("sibling-child".into())
            )
            .await
            .is_ok());
        assert!(registry
            .reserve_spawn_for_controller(
                &scope("controller-target-a"),
                &ResourceScopeKey::Coordinator
            )
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn controller_retirement_closes_all_future_targets_without_closing_owners() {
        let registry = Arc::new(BashHandleRegistry::new());
        let controller = ResourceScopeKey::Unattached("closed-child".into());
        assert!(!registry
            .retire_unattached_controller("closed-child")
            .await
            .unwrap()
            .has_failures());
        for owner in [scope("closed-target-one"), scope("closed-target-two")] {
            assert!(matches!(
                registry
                    .reserve_spawn_for_controller(&owner, &controller)
                    .await,
                Err(BashHandleError::SpawnFenced)
            ));
            assert!(registry.reserve_spawn(&owner).await.is_ok());
        }
        assert!(matches!(
            registry.reserve_spawn(&controller).await,
            Err(BashHandleError::SpawnFenced)
        ));
        let fence = registry.begin_teardown(&controller).await.unwrap();
        registry
            .reopen_spawn_admission(&controller, fence.generation())
            .await;
        assert!(matches!(
            registry
                .reserve_spawn_for_controller(&scope("reopened-owner"), &controller)
                .await,
            Err(BashHandleError::SpawnFenced)
        ));
    }

    #[tokio::test]
    async fn controller_retirement_survives_dropped_requester_and_reports_unregistered_launch() {
        let registry = Arc::new(BashHandleRegistry::new());
        let owner = scope("dropped-controller-owner");
        let controller = ResourceScopeKey::Unattached("dropped-controller".into());
        let mut reservation = registry
            .reserve_spawn_for_controller(&owner, &controller)
            .await
            .unwrap();
        {
            let close = registry.retire_unattached_controller("dropped-controller");
            tokio::pin!(close);
            poll_pending(close.as_mut()).await;
        }
        let entry = registry.get_existing(&controller).await.unwrap();
        let mut observation = entry.read().await.controller_retirement.clone().unwrap();
        reservation.mark_unregistered();
        drop(reservation);
        let completed = phoenix_time::timer::timeout(
            Duration::from_secs(5),
            observation.wait_for(Option::is_some),
        )
        .await
        .unwrap()
        .unwrap();
        let report = completed.as_ref().unwrap();
        assert_eq!(
            report.scope_uncertainty,
            Some(BashScopeUncertainty::UnregisteredLaunch)
        );
        assert!(report.live_handle_pgids.is_empty());
        assert!(report.kill_failures.is_empty());
        assert!(registry.reserve_spawn(&owner).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn controller_retirement_snapshot_deadline_is_shared_by_joiners() {
        let registry = Arc::new(BashHandleRegistry::new());
        let index = registry.handles_by_id.write().await;
        let first = registry.retire_unattached_controller("deadline-child");
        let second = registry.retire_unattached_controller("deadline-child");
        tokio::pin!(first, second);
        poll_pending(first.as_mut()).await;
        poll_pending(second.as_mut()).await;
        tokio::task::yield_now().await;
        phoenix_time::timer::advance(Duration::from_secs(
            super::super::reaper::SHUTDOWN_KILL_GRACE_SECONDS,
        ))
        .await;
        let report = first.await.unwrap();
        assert_eq!(
            report.scope_uncertainty,
            Some(BashScopeUncertainty::ControllerCleanupDeadline)
        );
        assert_eq!(second.await.unwrap(), report);
        drop(index);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn controller_retirement_invalid_incarnation_never_falls_back_to_raw_group() {
        let registry = Arc::new(BashHandleRegistry::new());
        let controller = ResourceScopeKey::Unattached("invalid-controller".into());
        let owner = scope("invalid-controller-owner");
        let mut child = tokio::process::Command::new("sleep")
            .arg("600")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pgid = i32::try_from(child.id().unwrap()).unwrap();
        let mut reservation = registry
            .reserve_spawn_for_controller(&owner, &controller)
            .await
            .unwrap();
        let handle = controller_handle(&controller, reservation.handle_id(), pgid);
        registry
            .commit_spawn(&mut reservation, handle.clone())
            .await
            .unwrap();
        let report = registry
            .retire_unattached_controller("invalid-controller")
            .await
            .unwrap();
        assert_eq!(report.kill_failures.len(), 1);
        assert!(
            child.try_wait().unwrap().is_none(),
            "raw PGID fallback killed a process without incarnation authority"
        );
        assert!(registry.get_by_id(&handle.handle_id).await.is_some());
        assert!(handle.state().await.is_live());
        child.kill().await.unwrap();
    }

    fn scope(name: &str) -> ResourceScopeKey {
        ResourceScopeKey::Work(phoenix_core::work_scope::WorkScopeId::parse(name).unwrap())
    }

    fn work_actor(id: &str) -> EffectiveResourceAccess {
        EffectiveResourceAccess::new(id, phoenix_core::work_scope::ResourceAuthority::Work)
    }

    fn make_handle(scope_name: &str, id: &str, ring_bytes_cap: usize) -> Arc<Handle> {
        Handle::new_live(
            scope(scope_name),
            HandleId::new(id),
            format!("cmd for {id}"),
            None,
            std::path::PathBuf::from("/tmp"),
            12345,
            12345,
            ring_bytes_cap,
        )
    }

    #[tokio::test(start_paused = true)]
    async fn prepared_target_drop_is_inert_and_original_permit_can_rollback() {
        fn assert_owned_send_static<T: Send + 'static>() {}
        fn drop_owned_future<F: std::future::Future + Send + 'static>(future: F) {
            drop(future);
        }
        assert_owned_send_static::<PreparedBashRetirement>();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let registry = BashHandleRegistry::with_lifecycle_sink(Some(tx));
        let owner = scope("prepared-bash-retirement");
        let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
        let handle = Handle::new_live(
            owner.clone(),
            reservation.handle_id().clone(),
            "test".into(),
            None,
            std::path::PathBuf::from("/tmp"),
            12345,
            12345,
            1024,
        );
        registry
            .commit_spawn(&mut reservation, handle.clone())
            .await
            .unwrap();
        let permit = registry.begin_retirement(&owner).await;
        let target = permit.exact_process_groups[0].clone();
        while rx.try_recv().is_ok() {}
        let generation = permit.generation;
        {
            let prepared = permit
                .prepare_target(
                    &target,
                    phoenix_time::timer::Instant::now() + Duration::from_secs(1),
                )
                .await
                .unwrap();
            drop(prepared);
            let prepared = permit
                .prepare_target(
                    &target,
                    phoenix_time::timer::Instant::now() + Duration::from_secs(1),
                )
                .await
                .unwrap();
            drop_owned_future(prepared.complete());
        }
        let table = permit.entry.read().await;
        assert!(table.teardown_started);
        assert_eq!(table.teardown_generation, generation.0);
        assert_eq!(table.admission.pending.load(Ordering::Acquire), 0);
        drop(table);
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(handle.live_pgid().await, Some(12345));
        registry.cancel_retirement(permit).await;
        assert!(registry.get_by_id(&handle.handle_id).await.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn prepared_completion_signals_and_verifies_only_selected_target() {
        let registry = BashHandleRegistry::new();
        let owner = scope("prepared-bash-one-of-two");
        let mut originals = Vec::new();
        for pid in [12345_u32, 12346] {
            let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
            let handle = Handle::new_live(
                owner.clone(),
                reservation.handle_id().clone(),
                "test".into(),
                None,
                std::path::PathBuf::from("/tmp"),
                i32::try_from(pid).expect("test pid fits pgid"),
                pid,
                1024,
            );
            registry
                .commit_spawn(&mut reservation, handle.clone())
                .await
                .unwrap();
            originals.push(handle);
        }
        let permit = registry.begin_retirement(&owner).await;
        let selected = permit.exact_process_groups[0].clone();
        let exact_handle = originals
            .iter()
            .find(|h| h.handle_id == selected.handle_id)
            .unwrap()
            .clone();
        let prepared = permit
            .prepare_target(
                &selected,
                phoenix_time::timer::Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap();
        let signaled = Arc::new(std::sync::Mutex::new(Vec::new()));
        let signal_log = Arc::clone(&signaled);
        let verified = Arc::new(std::sync::Mutex::new(Vec::new()));
        let verification_log = verified.clone();
        let outcome = prepared
            .complete_with(
                move |handle| {
                    assert!(Arc::ptr_eq(&handle, &exact_handle));
                    signal_log.lock().unwrap().push(handle.handle_id.clone());
                    async { Ok(()) }
                },
                move |target| {
                    verification_log.lock().unwrap().push(target);
                    async { Ok(false) }
                },
            )
            .await;
        assert!(
            matches!(&outcome, BashRetirementOutcome::Retired(report) if !report.has_failures())
        );
        assert_eq!(*signaled.lock().unwrap(), vec![selected.handle_id.clone()]);
        assert_eq!(*verified.lock().unwrap(), vec![selected.clone()]);
        assert_eq!(outcome.report().live_handle_pgids, vec![selected.pgid]);
        for handle in &originals {
            assert!(handle.kill_attempt().await.is_none());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stale_generation_and_expired_deadline_never_signal() {
        let registry = BashHandleRegistry::new();
        let owner = scope("prepared-bash-stale");
        let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
        let handle = Handle::new_live(
            owner.clone(),
            reservation.handle_id().clone(),
            "test".into(),
            None,
            std::path::PathBuf::from("/tmp"),
            12345,
            12345,
            1024,
        );
        registry
            .commit_spawn(&mut reservation, handle)
            .await
            .unwrap();
        let stale_permit = registry.begin_retirement(&owner).await;
        let stale_target = stale_permit.exact_process_groups[0].clone();
        let stale = stale_permit
            .prepare_target(
                &stale_target,
                phoenix_time::timer::Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap();
        let current_permit = registry.begin_retirement(&owner).await;
        let signaled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let signal_count = Arc::clone(&signaled);
        let outcome = stale
            .complete_with(
                move |_| {
                    signal_count.fetch_add(1, Ordering::SeqCst);
                    async { Ok(()) }
                },
                |_| async { Ok(false) },
            )
            .await;
        assert!(matches!(outcome, BashRetirementOutcome::StaleGeneration(_)));
        assert_eq!(signaled.load(Ordering::SeqCst), 0);
        registry.cancel_retirement(current_permit).await;

        let registry = BashHandleRegistry::new();
        let owner = scope("prepared-bash-expired");
        let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
        let handle = Handle::new_live(
            owner.clone(),
            reservation.handle_id().clone(),
            "test".into(),
            None,
            std::path::PathBuf::from("/tmp"),
            12345,
            12345,
            1024,
        );
        registry
            .commit_spawn(&mut reservation, handle)
            .await
            .unwrap();
        let permit = registry.begin_retirement(&owner).await;
        let target = permit.exact_process_groups[0].clone();
        let expired = permit
            .prepare_target(
                &target,
                phoenix_time::timer::Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap();
        phoenix_time::timer::advance(Duration::from_secs(1)).await;
        let signaled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let signal_count = Arc::clone(&signaled);
        let outcome = expired
            .complete_with(
                move |_| {
                    signal_count.fetch_add(1, Ordering::SeqCst);
                    async { Ok(()) }
                },
                |_| async { Ok(false) },
            )
            .await;
        assert_eq!(signaled.load(Ordering::SeqCst), 0);
        assert!(outcome.report().has_failures());
        registry.cancel_retirement(permit).await;
    }

    #[tokio::test]
    async fn preparation_rejects_duplicate_handle_target_and_inexact_identity() {
        let registry = BashHandleRegistry::new();
        let owner = scope("prepared-bash-mismatch");
        let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
        let handle = Handle::new_live(
            owner.clone(),
            reservation.handle_id().clone(),
            "test".into(),
            None,
            std::path::PathBuf::from("/tmp"),
            12345,
            12345,
            1024,
        );
        registry
            .commit_spawn(&mut reservation, handle)
            .await
            .unwrap();
        let mut permit = registry.begin_retirement(&owner).await;
        let original = permit.exact_process_groups[0].clone();
        let mut mismatch = original.clone();
        mismatch.pgid += 1;
        assert!(matches!(
            permit
                .prepare_target(&mismatch, phoenix_time::timer::Instant::now())
                .await,
            Err(BashRetirementPreparationError::TargetMismatch)
        ));
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(10);
        for field in ["pgid", "pid", "launch", "handle"] {
            let mut forged = original.clone();
            match field {
                "pgid" => forged.pgid += 1,
                "pid" => forged.pid = Some(forged.pid.unwrap() + 1),
                "launch" => forged.launch_identity.launch_uuid.push_str("-forged"),
                "handle" => forged.handle_id = HandleId::new("missing-handle"),
                _ => unreachable!(),
            }
            permit.exact_process_groups[0] = forged.clone();
            assert!(
                matches!(
                    permit.prepare_target(&forged, deadline).await,
                    Err(BashRetirementPreparationError::TargetMismatch)
                ),
                "forged {field}"
            );
        }
        permit.exact_process_groups[0] = original.clone();
        assert!(matches!(
            permit
                .prepare_target(&original, phoenix_time::timer::Instant::now())
                .await,
            Err(BashRetirementPreparationError::DeadlineExpired)
        ));
        permit.exact_process_groups.push(original.clone());
        assert!(matches!(
            permit
                .prepare_target(&original, phoenix_time::timer::Instant::now())
                .await,
            Err(BashRetirementPreparationError::TargetMismatch)
        ));
        registry.cancel_retirement(permit).await;
    }

    #[tokio::test(start_paused = true)]
    async fn prepared_retirement_observation_uses_only_original_remaining_budget() {
        struct ObservationGuard(Arc<AtomicBool>);
        impl Drop for ObservationGuard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let (_, permit, prepared, _) = prepared_fixture("prepared-shared-deadline").await;
        let original_deadline = prepared.deadline;
        let lock = permit.entry.write().await;
        let (signal_tx, mut signal_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let (observe_tx, mut observe_rx) = tokio::sync::oneshot::channel();
        let dropped = Arc::new(AtomicBool::new(false));
        let retained = dropped.clone();
        let mut cleanup = Box::pin(prepared.complete_with(
            |_| async move {
                signal_tx.send(()).unwrap();
                release_rx.await.unwrap();
                Ok(())
            },
            |_| async move {
                let _guard = ObservationGuard(retained);
                observe_tx.send(()).unwrap();
                std::future::pending::<std::io::Result<bool>>().await
            },
        ));
        poll_pending(cleanup.as_mut()).await;
        phoenix_time::timer::advance(Duration::from_millis(400)).await;
        drop(lock);
        poll_pending(cleanup.as_mut()).await;
        assert_eq!(signal_rx.try_recv(), Ok(()));
        phoenix_time::timer::advance(Duration::from_millis(400)).await;
        release_tx.send(()).unwrap();
        poll_pending(cleanup.as_mut()).await;
        assert_eq!(observe_rx.try_recv(), Ok(()));
        assert!(!dropped.load(Ordering::Acquire));
        phoenix_time::timer::advance(Duration::from_millis(200)).await;
        let outcome = cleanup.await;
        assert_eq!(phoenix_time::timer::Instant::now(), original_deadline);
        assert!(dropped.load(Ordering::Acquire));
        assert!(outcome.report().has_failures());
        assert!(permit.entry.try_write().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn native_preparation_refuses_expired_original_deadline() {
        let (registry, permit, prepared, handle) =
            prepared_fixture("native-preparation-expired").await;
        let original_deadline = prepared.deadline;
        phoenix_time::timer::advance(Duration::from_secs(1)).await;
        assert_eq!(phoenix_time::timer::Instant::now(), original_deadline);
        assert!(matches!(
            prepared.prepare_native().await,
            Err(NativeBashRetirementError::DeadlineExpired)
        ));
        assert!(handle.kill_attempt().await.is_none());
        assert!(permit.entry.try_write().is_ok());
        assert!(registry.reserve_spawn(&permit.work_scope).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn native_preparation_registry_wait_spends_original_deadline() {
        let (registry, permit, prepared, handle) =
            prepared_fixture("native-preparation-lock-deadline").await;
        let original_deadline = prepared.deadline;
        let lock = permit.entry.write().await;
        let mut preparation = Box::pin(prepared.prepare_native());
        poll_pending(preparation.as_mut()).await;
        phoenix_time::timer::advance(Duration::from_secs(1)).await;
        // The same original wait expires even while its registry writer stays held.
        assert!(matches!(
            preparation.await,
            Err(NativeBashRetirementError::DeadlineExpired)
        ));
        assert_eq!(phoenix_time::timer::Instant::now(), original_deadline);
        drop(lock);
        assert!(permit.entry.try_write().is_ok());
        assert!(handle.kill_attempt().await.is_none());
        assert!(registry.reserve_spawn(&permit.work_scope).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn native_preparation_refuses_replaced_generation_after_registry_wait() {
        let (registry, original, prepared, handle) =
            prepared_fixture("native-preparation-stale-generation").await;
        let replacement = registry.begin_retirement(&original.work_scope).await;
        assert_ne!(original.generation, replacement.generation);
        let lock = replacement.entry.write().await;
        let mut preparation = Box::pin(prepared.prepare_native());
        poll_pending(preparation.as_mut()).await;
        drop(lock);
        assert!(matches!(
            preparation.await,
            Err(NativeBashRetirementError::StaleGeneration)
        ));
        let table = original.entry.read().await;
        assert!(table.teardown_started);
        assert_eq!(table.teardown_generation, replacement.generation.0);
        drop(table);
        assert!(handle.kill_attempt().await.is_none());
        assert!(registry.reserve_spawn(&original.work_scope).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn native_preparation_cancellation_keeps_original_admission_closed() {
        let (registry, permit, prepared, handle) =
            prepared_fixture("native-preparation-cancellation").await;
        let lock = permit.entry.write().await;
        let mut preparation = Box::pin(prepared.prepare_native());
        poll_pending(preparation.as_mut()).await;
        drop(preparation);
        assert!(lock.teardown_started);
        assert_eq!(lock.teardown_generation, permit.generation.0);
        drop(lock);
        assert!(permit.entry.try_write().is_ok());
        assert!(handle.kill_attempt().await.is_none());
        assert!(registry.reserve_spawn(&permit.work_scope).await.is_err());
    }

    async fn prepared_fixture(
        name: &str,
    ) -> (
        BashHandleRegistry,
        BashRetirementPermit,
        PreparedBashRetirement,
        Arc<Handle>,
    ) {
        let registry = BashHandleRegistry::new();
        let owner = scope(name);
        let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
        let handle = Handle::new_live(
            owner.clone(),
            reservation.handle_id().clone(),
            "test".into(),
            None,
            std::path::PathBuf::from("/tmp"),
            12345,
            12345,
            1024,
        );
        registry
            .commit_spawn(&mut reservation, handle.clone())
            .await
            .unwrap();
        let permit = registry.begin_retirement(&owner).await;
        let prepared = permit
            .prepare_target(
                &permit.exact_process_groups[0],
                phoenix_time::timer::Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap();
        (registry, permit, prepared, handle)
    }

    #[tokio::test(start_paused = true)]
    async fn prepared_retirement_lock_contention_spends_original_deadline() {
        let (registry, permit, prepared, handle) = prepared_fixture("prepared-lock-deadline").await;
        let lock = permit.entry.write().await;
        let mut cleanup = Box::pin(prepared.complete_with(
            |_| async { panic!("expired lock waiter must not signal") },
            |_| async { panic!("expired lock waiter must not observe success") },
        ));
        poll_pending(cleanup.as_mut()).await;
        phoenix_time::timer::advance(Duration::from_secs(1)).await;
        let outcome = cleanup.await;
        assert!(outcome.report().has_failures());
        assert_eq!(outcome.report().live_handle_pgids, vec![12345]);
        assert_eq!(outcome.report().kill_failures.len(), 1);
        drop(lock);
        registry.cancel_retirement(permit).await;
        assert!(registry.get_by_id(&handle.handle_id).await.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn prepared_retirement_keeps_generation_excluded_through_observation() {
        let (_, permit, prepared, _) = prepared_fixture("prepared-generation-exclusion").await;
        let entry = permit.entry.clone();
        let (entered_tx, mut entered_rx) = tokio::sync::oneshot::channel();
        let (observed_tx, observed_rx) = tokio::sync::oneshot::channel();
        let mut cleanup = Box::pin(prepared.complete_with(
            move |_| async move {
                assert!(
                    entry.try_write().is_err(),
                    "generation must remain excluded during signal"
                );
                entered_tx.send(()).unwrap();
                Ok(())
            },
            |_| async move {
                observed_rx.await.unwrap();
                Ok(false)
            },
        ));
        poll_pending(cleanup.as_mut()).await;
        assert_eq!(entered_rx.try_recv(), Ok(()));
        assert!(
            permit.entry.try_write().is_err(),
            "generation must remain excluded during observation"
        );
        observed_tx.send(()).unwrap();
        assert!(
            matches!(cleanup.await, BashRetirementOutcome::Retired(report) if !report.has_failures())
        );
        assert!(permit.entry.try_write().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn prepared_retirement_signal_timeout_drops_owned_signal_and_reports_exact_failure() {
        struct SignalGuard(Arc<AtomicBool>);
        impl Drop for SignalGuard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let (_, permit, prepared, _) = prepared_fixture("prepared-signal-deadline").await;
        let dropped = Arc::new(AtomicBool::new(false));
        let retained = dropped.clone();
        let mut cleanup = Box::pin(prepared.complete_with(
            move |_| async move {
                let _guard = SignalGuard(retained);
                std::future::pending::<std::io::Result<()>>().await
            },
            |_| async { panic!("incomplete signal must not produce absence") },
        ));
        poll_pending(cleanup.as_mut()).await;
        assert!(!dropped.load(Ordering::Acquire));
        phoenix_time::timer::advance(Duration::from_secs(1)).await;
        let outcome = cleanup.await;
        assert!(dropped.load(Ordering::Acquire));
        assert!(outcome.report().has_failures());
        assert_eq!(outcome.report().live_handle_pgids, vec![12345]);
        assert_eq!(outcome.report().kill_failures.len(), 1);
        assert!(permit.entry.try_write().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn prepared_retirement_reports_selected_observation_failure() {
        for still_live in [true, false] {
            let (_registry, permit, prepared, _handle) =
                prepared_fixture("prepared-observation-failure").await;
            let selected = permit.exact_process_groups[0].clone();
            let outcome = prepared
                .complete_with(
                    |_| async { Ok(()) },
                    |target| {
                        assert_eq!(target, selected);
                        std::future::ready(if still_live {
                            Ok(true)
                        } else {
                            Err(std::io::Error::other("selected observation failed"))
                        })
                    },
                )
                .await;
            assert!(outcome.report().has_failures());
            assert_eq!(outcome.report().live_handle_pgids, vec![12345]);
            assert_eq!(outcome.report().kill_failures.len(), 1);
            assert_eq!(outcome.report().kill_failures[0].0, selected.pgid);
            assert!(outcome.report().kill_failures[0].1.contains(if still_live {
                "remains live"
            } else {
                "selected observation failed"
            }));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn prepared_retirement_preserves_scope_uncertainty_and_selected_signal_failure() {
        let (_, permit, prepared, _) = prepared_fixture("prepared-exact-failure").await;
        permit
            .entry
            .read()
            .await
            .admission
            .unverified_launch
            .store(true, Ordering::Release);
        let outcome = prepared
            .complete_with(
                |_| async { Err(std::io::Error::other("selected signal refused")) },
                |_| async { panic!("failed signal cannot produce absence") },
            )
            .await;
        assert!(outcome.report().has_failures());
        assert_eq!(outcome.report().live_handle_pgids, vec![12345]);
        assert_eq!(outcome.report().kill_failures.len(), 1);
        assert_eq!(
            outcome.report().scope_uncertainty,
            Some(BashScopeUncertainty::UnregisteredLaunch)
        );
    }

    fn launch_identity(pid: u32, launch_uuid: &str) -> BashLaunchIdentity {
        BashLaunchIdentity {
            process: ProcessIdentity {
                pid,
                start_time: u128::from(pid).saturating_mul(100),
            },
            launch_uuid: launch_uuid.to_string(),
        }
    }

    fn make_handle_with_identity(
        scope_name: &str,
        id: &str,
        launch_uuid: &str,
        process_group_id: i32,
        process_id: u32,
        ring_bytes_cap: usize,
    ) -> Arc<Handle> {
        Handle::new_live_for_actor_with_owner_and_launch_identity(
            scope(scope_name),
            HandleId::new(id),
            launch_identity(process_id, launch_uuid),
            "system".to_string(),
            phoenix_core::work_scope::ResourceAuthority::Work,
            format!("cmd for {id}"),
            None,
            std::path::PathBuf::from("."),
            process_group_id,
            process_id,
            ring_bytes_cap,
        )
    }

    fn make_handle_with_process(
        scope_name: &str,
        id: &str,
        process_group_id: i32,
        process_id: u32,
        ring_bytes_cap: usize,
    ) -> Arc<Handle> {
        make_handle_with_identity(
            scope_name,
            id,
            &format!("launch-{id}"),
            process_group_id,
            process_id,
            ring_bytes_cap,
        )
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_parser_accepts_non_utf8_comm() {
        let stat = b"123 (bad-\xff-name) S 1 77 77 0";
        assert_eq!(parse_linux_proc_stat(stat), Some((b'S', 77)));
    }

    /// REQ-WSUI-007: `emit_lifecycle` publishes a `BashLifecycleEvent`
    /// carrying the affected scope when a sink is wired, and is a no-op
    /// (no panic, no phantom event) when it is not. Mirrors the browser
    /// manager's `emit_lifecycle_round_trips_through_sink`.
    #[tokio::test]
    async fn emit_lifecycle_round_trips_through_sink() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let registry = BashHandleRegistry::with_lifecycle_sink(Some(tx));
        let a = scope("conv-A");
        let b = scope("conv-B");
        registry.emit_lifecycle(
            &a,
            Some(HandleId::new("b-a")),
            BashLifecyclePhase::Spawned,
            None,
            None,
        );
        registry.emit_lifecycle(
            &b,
            None,
            BashLifecyclePhase::Terminal,
            None,
            Some(BashTerminalEffect::InventoryOnly),
        );

        let e1 = rx.try_recv().expect("first event missing");
        assert_eq!(e1.owner, a);
        assert_eq!(e1.handle_id, Some(HandleId::new("b-a")));
        assert_eq!(e1.phase, BashLifecyclePhase::Spawned);
        assert_eq!(e1.terminal_effect, None);
        let e2 = rx.try_recv().expect("second event missing");
        assert_eq!(e2.owner, b);
        assert_eq!(e2.handle_id, None);
        assert_eq!(e2.phase, BashLifecyclePhase::Terminal);
        assert_eq!(e2.terminal_effect, Some(BashTerminalEffect::InventoryOnly));
        assert!(rx.try_recv().is_err(), "no more events expected");
    }

    #[tokio::test]
    async fn emit_lifecycle_without_sink_is_no_op() {
        let registry = BashHandleRegistry::new();
        let scope = scope("conv-X");
        registry.emit_lifecycle(
            &scope,
            Some(HandleId::new("b-x")),
            BashLifecyclePhase::Spawned,
            None,
            None,
        );
        assert!(registry.lifecycle_sink().is_none());
    }

    #[tokio::test]
    async fn live_coordinator_handles_excludes_work_and_terminal_entries() {
        let registry = BashHandleRegistry::new();
        let coordinator = Handle::new_live_for_actor_with_owner_and_launch_identity(
            ResourceScopeKey::Coordinator,
            HandleId::new("b-coordinator"),
            launch_identity(31, "coordinator-live"),
            "global".to_string(),
            phoenix_core::work_scope::ResourceAuthority::Work,
            "sleep 60".to_string(),
            Some("global command".to_string()),
            std::path::PathBuf::from("/repo"),
            31,
            31,
            RING_BUFFER_BYTES,
        );
        registry
            .register_existing_handle(&scope("environment"), coordinator.clone())
            .await;
        registry
            .register_existing_handle(
                &scope("work"),
                make_handle("work", "b-work", RING_BUFFER_BYTES),
            )
            .await;

        let live = registry.live_coordinator_handles().await;
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].handle_id.0, "b-coordinator");
        assert_eq!(live[0].working_dir, std::path::PathBuf::from("/repo"));

        coordinator
            .transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                std::time::Duration::ZERO,
                phoenix_time::SystemTime::now(),
                20,
            )
            .await;
        assert!(registry.live_coordinator_handles().await.is_empty());
    }

    #[tokio::test]
    async fn handle_ids_are_globally_unique_across_owners() {
        let registry = BashHandleRegistry::new();
        let a = registry
            .reserve_spawn(&scope("conv-a"))
            .await
            .expect("reserve a");
        let b = registry
            .reserve_spawn(&scope("conv-b"))
            .await
            .expect("reserve b");
        let c = registry
            .reserve_spawn(&scope("conv-a"))
            .await
            .expect("reserve c");
        assert!(a.handle_id().as_str().starts_with("b-"));
        assert_ne!(a.handle_id(), b.handle_id());
        assert_ne!(a.handle_id(), c.handle_id());
        assert_ne!(b.handle_id(), c.handle_id());
    }

    #[tokio::test]
    async fn owner_local_inventory_and_removal_leave_other_owner_intact() {
        let registry = BashHandleRegistry::new();
        let owner_a = scope("conv-a");
        let owner_b = scope("conv-b");
        let table_a = registry.get_or_create(&owner_a).await;
        let table_b = registry.get_or_create(&owner_b).await;
        table_a
            .write()
            .await
            .insert(make_handle("conv-a", "b-1", RING_BUFFER_BYTES));
        table_b
            .write()
            .await
            .insert(make_handle("conv-b", "b-2", RING_BUFFER_BYTES));

        assert_eq!(registry.owner_handles(&owner_a).await.len(), 1);
        assert_eq!(registry.owner_handles(&owner_b).await.len(), 1);
        let _ = registry.remove(&owner_a).await;
        assert!(registry.owner_handles(&owner_a).await.is_empty());
        assert_eq!(registry.owner_handles(&owner_b).await.len(), 1);
    }

    #[tokio::test]
    async fn reservation_abort_and_commit_behave_as_expected() {
        let registry = BashHandleRegistry::new();
        let owner = scope("conv-a");

        let reservation = registry.reserve_spawn(&owner).await.expect("reserve abort");
        let aborted_id = reservation.handle_id().clone();
        registry.abort_spawn(reservation);
        assert!(registry.get_by_id(&aborted_id).await.is_none());

        let mut reservation = registry
            .reserve_spawn(&owner)
            .await
            .expect("reserve commit");
        let committed_id = reservation.handle_id().clone();
        reservation.mark_launched();
        let inserted = registry
            .commit_spawn(
                &mut reservation,
                Handle::new_live(
                    owner.clone(),
                    committed_id.clone(),
                    "pwd".into(),
                    None,
                    std::path::PathBuf::from("/tmp"),
                    12345,
                    12345,
                    RING_BUFFER_BYTES,
                ),
            )
            .await
            .expect("commit spawn");
        assert_eq!(inserted.handle_id, committed_id);
        assert!(registry.get_by_id(&committed_id).await.is_some());
    }

    #[tokio::test]
    async fn launched_registered_commit_drop_does_not_mark_scope_uncertain() {
        let registry = BashHandleRegistry::new();
        let owner = scope("launched-registered-drop");
        let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
        let handle_id = reservation.handle_id().clone();
        reservation.mark_launched();
        registry
            .commit_spawn(
                &mut reservation,
                make_handle(
                    "launched-registered-drop",
                    handle_id.as_str(),
                    RING_BUFFER_BYTES,
                ),
            )
            .await
            .unwrap();
        drop(reservation);

        let table = registry.get_existing(&owner).await.unwrap();
        let table = table.read().await;
        assert!(!table.admission.unverified_launch.load(Ordering::Acquire));
        assert_eq!(table.admission.pending.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn teardown_fences_new_spawn_admission() {
        let registry = BashHandleRegistry::new();
        let owner = scope("conv-a");
        registry.get_or_create(&owner).await;
        let _ = registry
            .begin_teardown(&owner)
            .await
            .expect("begin teardown");
        assert!(registry.reserve_spawn(&owner).await.is_err());
    }

    #[tokio::test]
    async fn failed_lifecycle_mutation_can_reopen_spawn_admission() {
        let registry = BashHandleRegistry::new();
        let owner = scope("conv-a");
        let generation = registry
            .begin_teardown(&owner)
            .await
            .expect("teardown")
            .generation();
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));

        assert!(registry.reopen_spawn_admission(&owner, generation).await);
        assert!(registry.reserve_spawn(&owner).await.is_ok());
    }

    #[tokio::test]
    async fn stale_lifecycle_failure_cannot_reopen_newer_teardown() {
        let registry = BashHandleRegistry::new();
        let owner = scope("conv-a");
        let stale = registry
            .begin_teardown(&owner)
            .await
            .expect("first teardown")
            .generation();
        let current = registry
            .begin_teardown(&owner)
            .await
            .expect("second teardown")
            .generation();

        assert!(!registry.reopen_spawn_admission(&owner, stale).await);
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));
        assert!(registry.reopen_spawn_admission(&owner, current).await);
        assert!(registry.reserve_spawn(&owner).await.is_ok());
    }

    #[tokio::test]
    async fn browser_teardown_does_not_supersede_pending_owner() {
        let registry = BashHandleRegistry::new();
        let owner = scope("pending-owner");
        let reservation = registry.reserve_spawn(&owner).await.unwrap();
        let retirement = registry.begin_retirement(&owner);
        tokio::pin!(retirement);
        assert!(
            phoenix_time::timer::timeout(Duration::from_millis(20), &mut retirement)
                .await
                .is_err()
        );

        assert!(registry.try_begin_teardown(&owner).await.is_none());
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));
        drop(reservation);
        let permit = phoenix_time::timer::timeout(Duration::from_secs(2), &mut retirement)
            .await
            .expect("original retirement must settle");
        assert!(matches!(
            registry.complete_retirement(&permit).await,
            BashRetirementOutcome::AbsenceVerified(_)
        ));
        registry.cancel_retirement(permit).await;
        assert!(registry.reserve_spawn(&owner).await.is_ok());
    }

    #[tokio::test]
    async fn browser_teardown_does_not_reassert_released_or_newer_fence() {
        for reopen_newer in [false, true] {
            let registry = BashHandleRegistry::new();
            let owner = scope("superseded-browser");
            let reservation = registry.reserve_spawn(&owner).await.unwrap();
            let browser = registry.try_begin_teardown(&owner);
            tokio::pin!(browser);
            assert!(
                phoenix_time::timer::timeout(Duration::from_millis(20), &mut browser)
                    .await
                    .is_err()
            );
            let newer = registry.begin_retirement(&owner);
            tokio::pin!(newer);
            assert!(
                phoenix_time::timer::timeout(Duration::from_millis(20), &mut newer)
                    .await
                    .is_err()
            );

            drop(reservation);
            let permit = phoenix_time::timer::timeout(Duration::from_secs(2), &mut newer)
                .await
                .expect("newer retirement must settle");
            if reopen_newer {
                registry.cancel_retirement(permit).await;
            }
            assert!(
                phoenix_time::timer::timeout(Duration::from_secs(2), &mut browser)
                    .await
                    .expect("superseded browser waiter must settle")
                    .is_none()
            );
            if reopen_newer {
                assert!(registry.reserve_spawn(&owner).await.is_ok());
            } else {
                assert!(matches!(
                    registry.reserve_spawn(&owner).await,
                    Err(BashHandleError::SpawnFenced)
                ));
            }
        }
    }

    #[tokio::test]
    async fn browser_teardown_completion_preserves_fence_generation() {
        for superseded in [false, true] {
            let registry = BashHandleRegistry::new();
            let owner = scope("browser-completion");
            let fence = registry.try_begin_teardown(&owner).await.unwrap();
            let newer = if superseded {
                Some(registry.begin_retirement(&owner).await)
            } else {
                None
            };

            let outcome = registry.complete_teardown(&fence).await;
            assert_eq!(
                outcome.report().teardown_generation,
                Some(fence.generation())
            );
            assert!(matches!(
                registry.reserve_spawn(&owner).await,
                Err(BashHandleError::SpawnFenced)
            ));
            if let Some(permit) = newer {
                assert!(matches!(outcome, BashRetirementOutcome::StaleGeneration(_)));
                assert!(
                    !registry
                        .reopen_spawn_admission(&owner, fence.generation())
                        .await
                );
                assert!(matches!(
                    registry.complete_retirement(&permit).await,
                    BashRetirementOutcome::AbsenceVerified(_)
                ));
                registry.cancel_retirement(permit).await;
            } else {
                assert!(matches!(outcome, BashRetirementOutcome::AbsenceVerified(_)));
                assert!(
                    registry
                        .reopen_spawn_admission(&owner, fence.generation())
                        .await
                );
            }
            assert!(registry.reserve_spawn(&owner).await.is_ok());
        }
    }

    #[tokio::test]
    async fn browser_teardown_cancellation_keeps_pending_admission_fenced() {
        let registry = BashHandleRegistry::new();
        let owner = scope("cancelled-browser");
        let reservation = registry.reserve_spawn(&owner).await.unwrap();
        {
            let browser = registry.try_begin_teardown(&owner);
            tokio::pin!(browser);
            assert!(
                phoenix_time::timer::timeout(Duration::from_millis(20), &mut browser)
                    .await
                    .is_err()
            );
        }
        assert!(registry.try_begin_teardown(&owner).await.is_none());
        drop(reservation);
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));
        let permit = registry.begin_retirement(&owner).await;
        assert!(matches!(
            registry.complete_retirement(&permit).await,
            BashRetirementOutcome::AbsenceVerified(_)
        ));
    }

    #[tokio::test]
    async fn teardown_of_unseen_owner_installs_spawn_fence() {
        let registry = BashHandleRegistry::new();
        let owner = scope("never-spawned");
        assert!(registry.get_existing(&owner).await.is_none());
        assert!(registry.begin_teardown(&owner).await.is_some());
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));
    }

    #[tokio::test]
    async fn pending_reservation_counts_against_cap() {
        let registry = BashHandleRegistry::with_caps(RING_BUFFER_BYTES, 1);
        let owner = scope("conv-a");
        let _reservation = registry.reserve_spawn(&owner).await.expect("first slot");
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::HandleCapReached { cap: 1, .. })
        ));
    }

    #[tokio::test]
    async fn gated_commit_does_not_count_live_handle_and_reservation_twice() {
        let registry = BashHandleRegistry::with_caps(RING_BUFFER_BYTES, 2);
        let owner = scope("gated-cap");
        let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
        let handle_id = reservation.handle_id().to_string();
        reservation.mark_launched();
        registry
            .commit_spawn_gated(
                &mut reservation,
                make_handle("gated-cap", &handle_id, RING_BUFFER_BYTES),
            )
            .await
            .unwrap();

        let _second = registry.reserve_spawn(&owner).await.unwrap();
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::HandleCapReached { cap: 2, .. })
        ));
        drop(reservation);
    }

    #[tokio::test]
    async fn registered_gated_launches_release_capacity_but_remain_pending_for_teardown() {
        let registry = Arc::new(BashHandleRegistry::with_caps(RING_BUFFER_BYTES, 8));
        let owner = scope("four-gated-launches");
        let mut gates = Vec::new();
        for index in 0..4 {
            let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
            let handle_id = reservation.handle_id().to_string();
            reservation.mark_launched();
            registry
                .commit_spawn_gated(
                    &mut reservation,
                    make_handle(&format!("gated-{index}"), &handle_id, RING_BUFFER_BYTES),
                )
                .await
                .unwrap();
            gates.push(reservation);
        }
        let fifth = registry.reserve_spawn(&owner).await.unwrap();

        let teardown = {
            let registry = registry.clone();
            let owner = owner.clone();
            tokio::spawn(async move { registry.begin_teardown(&owner).await })
        };
        tokio::task::yield_now().await;
        assert!(
            !teardown.is_finished(),
            "registered gate leases remain pending"
        );

        // A gate lease settles exactly once; dropping its reservation afterward is inert.
        registry.abort_spawn(gates.pop().unwrap());
        assert!(
            !teardown.is_finished(),
            "other registered launches remain pending"
        );
        drop(gates);
        drop(fifth);
        assert!(teardown.await.expect("join").is_some());
        let table = registry.get_existing(&owner).await.unwrap();
        assert_eq!(
            table.read().await.admission.pending.load(Ordering::Acquire),
            0
        );
    }

    #[tokio::test]
    async fn settling_registered_gate_preserves_unrelated_launch_uncertainty() {
        let registry = BashHandleRegistry::new();
        let owner = scope("unrelated-uncertainty");
        let mut registered = registry.reserve_spawn(&owner).await.unwrap();
        let handle_id = registered.handle_id().to_string();
        registry
            .commit_spawn_gated(
                &mut registered,
                make_handle("registered-gate", &handle_id, RING_BUFFER_BYTES),
            )
            .await
            .unwrap();
        let mut uncertain = registry.reserve_spawn(&owner).await.unwrap();
        uncertain.mark_unregistered();
        drop(uncertain);
        registry.abort_spawn(registered);
        let table = registry.get_existing(&owner).await.unwrap();
        let table = table.read().await;
        assert!(table.admission.unverified_launch.load(Ordering::Acquire));
        assert_eq!(table.admission.pending.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn dropped_reservation_releases_teardown_waiter() {
        let registry = Arc::new(BashHandleRegistry::new());
        let owner = scope("conv-a");
        let reservation = registry.reserve_spawn(&owner).await.expect("reservation");
        let teardown = {
            let registry = registry.clone();
            let owner = owner.clone();
            tokio::spawn(async move { registry.begin_teardown(&owner).await })
        };
        tokio::task::yield_now().await;
        assert!(!teardown.is_finished());
        drop(reservation);
        assert!(teardown.await.expect("join").is_some());
    }

    #[tokio::test]
    async fn teardown_waits_for_admitted_spawn_to_settle() {
        let registry = Arc::new(BashHandleRegistry::new());
        let owner = scope("conv-a");
        let reservation = registry.reserve_spawn(&owner).await.expect("reservation");
        let teardown = {
            let registry = registry.clone();
            let owner = owner.clone();
            tokio::spawn(async move { registry.begin_teardown(&owner).await })
        };
        tokio::task::yield_now().await;
        assert!(!teardown.is_finished());
        registry.abort_spawn(reservation);
        assert!(teardown.await.expect("join").is_some());
    }

    #[tokio::test]
    async fn preserved_owner_still_accepts_spawns() {
        let registry = Arc::new(BashHandleRegistry::new());
        let owner = scope("conv-a");
        let actor = work_actor("owner");
        let _ = registry.get_or_create(&owner).await;
        let _ = cascade_bash_on_delete(&registry, &owner, &actor, Some(&owner)).await;
        assert!(registry.reserve_spawn(&owner).await.is_ok());
    }

    #[tokio::test]
    async fn cap_rejects_when_live_count_at_cap() {
        let registry = BashHandleRegistry::with_caps(RING_BUFFER_BYTES, 2);
        let handles_arc = registry.get_or_create(&scope("conv-1")).await;
        let mut guard = handles_arc.write().await;
        // Insert two live handles — at the cap.
        guard.insert(make_handle("conv-1", "b-1", RING_BUFFER_BYTES));
        guard.insert(make_handle("conv-1", "b-2", RING_BUFFER_BYTES));
        // Now check_cap must reject.
        let err = guard.check_cap(2).await.unwrap_err();
        match err {
            BashHandleError::HandleCapReached { cap, live_handles } => {
                assert_eq!(cap, 2);
                assert_eq!(live_handles.len(), 2);
                let ids: Vec<&str> = live_handles
                    .iter()
                    .map(|s| s.handle.as_str())
                    .collect::<Vec<_>>();
                assert!(ids.contains(&"b-1") && ids.contains(&"b-2"));
            }
            BashHandleError::SpawnFenced => panic!("expected cap rejection"),
        }
    }

    #[tokio::test]
    async fn cap_rejection_includes_cmd_and_age() {
        let registry = BashHandleRegistry::with_caps(RING_BUFFER_BYTES, 1);
        let handles_arc = registry.get_or_create(&scope("conv-1")).await;
        let mut guard = handles_arc.write().await;
        guard.insert(make_handle("conv-1", "b-1", RING_BUFFER_BYTES));
        let err = guard.check_cap(1).await.unwrap_err();
        let BashHandleError::HandleCapReached { live_handles, .. } = err else {
            panic!("expected cap rejection");
        };
        assert_eq!(live_handles[0].cmd, "cmd for b-1");
        // age is recent; just assert it's a u64 (>= 0).
        let _ = live_handles[0].age_seconds;
    }

    #[tokio::test]
    async fn tombstoned_handle_does_not_count_against_cap() {
        let registry = BashHandleRegistry::with_caps(RING_BUFFER_BYTES, 1);
        let handles_arc = registry.get_or_create(&scope("conv-1")).await;
        let mut guard = handles_arc.write().await;
        let h = guard.insert(make_handle("conv-1", "b-1", RING_BUFFER_BYTES));

        // Cap is 1; live_count == 1 right now → reject.
        assert!(guard.check_cap(1).await.is_err());

        // Demote the handle to tombstoned (process exited).
        let did_transition = h
            .transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                std::time::Duration::from_millis(1),
                phoenix_time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1),
                crate::bash::handle::TOMBSTONE_TAIL_LINES,
            )
            .await;
        assert!(did_transition);

        // Live count is now 0; cap allows another spawn.
        assert!(guard.check_cap(1).await.is_ok());
        assert_eq!(guard.live_count().await, 0);
        // The tombstoned handle is still resolvable.
        assert!(guard.get(&HandleId::new("b-1")).is_some());
    }

    #[tokio::test]
    async fn check_cap_passes_below_cap() {
        let registry = BashHandleRegistry::with_caps(RING_BUFFER_BYTES, 8);
        let handles_arc = registry.get_or_create(&scope("conv-1")).await;
        let guard = handles_arc.read().await;
        // Empty scope: live_count = 0; cap = 8 → ok.
        assert!(guard.check_cap(8).await.is_ok());
    }

    #[tokio::test]
    async fn get_or_create_returns_same_arc_for_same_scope() {
        let registry = BashHandleRegistry::new();
        let a = registry.get_or_create(&scope("conv-1")).await;
        let b = registry.get_or_create(&scope("conv-1")).await;
        assert!(Arc::ptr_eq(&a, &b));
    }

    /// Conversations assigned the same durable work scope share one handle
    /// table, while a distinct opaque scope remains isolated (REQ-BASH-WS-001).
    #[tokio::test]
    async fn get_or_create_shares_table_across_work_scope() {
        let registry = BashHandleRegistry::new();
        let shared = scope("opaque-shared");
        let a = registry.get_or_create(&shared).await;
        let b = registry.get_or_create(&shared).await;
        assert!(Arc::ptr_eq(&a, &b));

        let distinct = scope("opaque-distinct");
        let c = registry.get_or_create(&distinct).await;
        assert!(!Arc::ptr_eq(&a, &c));
    }

    /// Approval scope-flip: a handle table opened under the conversation
    /// scope is reachable under the worktree scope after a rekey, and the old
    /// scope is empty. The moved table is the SAME `Arc` (the live process is
    /// untouched — only the lookup key changed).
    /// Occupied destination: the pre-existing `new` entry is preserved and the
    /// `old` entry is left in place — neither is clobbered.
    #[tokio::test]
    async fn snapshot_live_pgids_collects_across_scopes() {
        let registry = BashHandleRegistry::new();
        let scope_a = registry.get_or_create(&scope("conv-a")).await;
        let scope_b = registry.get_or_create(&scope("conv-b")).await;
        {
            let mut g = scope_a.write().await;
            let mut h = make_handle("conv-a", "b-1", RING_BUFFER_BYTES);
            // Override pgid via construction — we built it with 12345 in
            // make_handle. Just use that.
            let _ = Arc::get_mut(&mut h); // ensure no aliasing for the assertion below
            g.insert(h);
        }
        {
            let mut g = scope_b.write().await;
            g.insert(make_handle("conv-b", "b-1", RING_BUFFER_BYTES));
        }
        let pgids = registry.snapshot_live_pgids().await;
        // Both handles share pgid 12345 (test fixture).
        assert_eq!(pgids.len(), 2);
        assert!(pgids.iter().all(|&p| p == 12345));
    }

    #[tokio::test]
    async fn snapshot_live_pgids_skips_tombstoned() {
        let registry = BashHandleRegistry::new();
        let handles_arc = registry.get_or_create(&scope("conv-1")).await;
        let h = {
            let mut g = handles_arc.write().await;
            g.insert(make_handle("conv-1", "b-1", RING_BUFFER_BYTES))
        };
        h.transition_to_terminal(
            FinalCause::Exited { exit_code: Some(0) },
            std::time::Duration::from_millis(1),
            phoenix_time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1),
            crate::bash::handle::TOMBSTONE_TAIL_LINES,
        )
        .await;
        let pgids = registry.snapshot_live_pgids().await;
        assert!(
            pgids.is_empty(),
            "tombstoned handles must not appear in live pgid snapshot"
        );
    }

    #[tokio::test]
    async fn remove_drains_but_preserves_teardown_fence() {
        let registry = BashHandleRegistry::new();
        let owner = scope("conv-1");
        let _ = registry.get_or_create(&owner).await;
        assert!(registry.begin_teardown(&owner).await.is_some());
        assert!(registry.remove(&owner).await.is_some());
        assert_eq!(registry.scope_count().await, 1);
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));
    }

    #[tokio::test]
    async fn begin_retirement_snapshots_exact_handle_ids_and_pgids() {
        let registry = BashHandleRegistry::new();
        let owner = scope("conv-retire-snapshot");
        let handles = registry.get_or_create(&owner).await;
        {
            let mut table = handles.write().await;
            table.insert(make_handle_with_process(
                "conv-retire-snapshot",
                "b-1",
                1111,
                2111,
                RING_BUFFER_BYTES,
            ));
            table.insert(make_handle_with_process(
                "conv-retire-snapshot",
                "b-2",
                2222,
                3222,
                RING_BUFFER_BYTES,
            ));
        }

        let permit = registry.begin_retirement(&owner).await;
        let mut exact = permit.exact_process_groups.clone();
        exact.sort_by(|a, b| a.handle_id.cmp(&b.handle_id));
        assert_eq!(permit.work_scope, owner);
        assert_eq!(exact.len(), 2);
        assert_eq!(exact[0].handle_id, HandleId::new("b-1"));
        assert_eq!(
            exact[0].launch_identity,
            launch_identity(2111, "launch-b-1")
        );
        assert_eq!(exact[0].pgid, 1111);
        assert_eq!(exact[0].pid, Some(2111));
        assert_eq!(exact[1].handle_id, HandleId::new("b-2"));
        assert_eq!(
            exact[1].launch_identity,
            launch_identity(3222, "launch-b-2")
        );
        assert_eq!(exact[1].pgid, 2222);
        assert_eq!(exact[1].pid, Some(3222));
        assert!(registry.get_by_id(&HandleId::new("b-1")).await.is_none());
        assert!(registry.get_by_id(&HandleId::new("b-2")).await.is_none());
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));
    }

    #[tokio::test]
    async fn stale_retirement_permit_does_not_clear_newer_fence() {
        let registry = BashHandleRegistry::new();
        let owner = scope("conv-stale-retire");
        let stale = registry.begin_retirement(&owner).await;
        let current = registry.begin_retirement(&owner).await;

        assert!(matches!(
            registry.complete_retirement(&stale).await,
            BashRetirementOutcome::StaleGeneration(_)
        ));
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));
        assert!(matches!(
            registry.complete_retirement(&current).await,
            BashRetirementOutcome::AbsenceVerified(_)
        ));
    }

    #[tokio::test]
    async fn work_scope_teardown_removes_coordinator_controlled_handle() {
        let registry = Arc::new(BashHandleRegistry::new());
        let lifecycle_scope = scope("inspected-work");
        let handle = Handle::new_live_for_actor_with_owner(
            ResourceScopeKey::Coordinator,
            HandleId::new("b-coordinator"),
            "coordinator".to_string(),
            phoenix_core::work_scope::ResourceAuthority::Work,
            "pwd".to_string(),
            None,
            std::path::PathBuf::from("/tmp"),
            12345,
            12345,
            RING_BUFFER_BYTES,
        );
        registry
            .register_existing_handle(&lifecycle_scope, handle.clone())
            .await;
        handle
            .transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                std::time::Duration::from_millis(1),
                phoenix_time::SystemTime::now(),
                crate::bash::handle::TOMBSTONE_TAIL_LINES,
            )
            .await;

        assert_eq!(registry.owner_handles(&lifecycle_scope).await.len(), 1);
        let report =
            cascade_bash_on_delete(&registry, &lifecycle_scope, &work_actor("owner"), None).await;
        assert!(report.kill_failures.is_empty());
        assert!(registry.owner_handles(&lifecycle_scope).await.is_empty());
    }

    #[tokio::test]
    async fn cascade_bash_on_delete_no_entry_is_clean() {
        let registry = Arc::new(BashHandleRegistry::new());
        let report = cascade_bash_on_delete(
            &registry,
            &scope("never-existed"),
            &work_actor("owner"),
            None,
        )
        .await;
        assert!(report.kill_failures.is_empty());
        assert!(report.live_handle_pgids.is_empty());
        assert!(report.live_handle_pids.is_empty());
        assert!(report.kill_pending_kernel_pids.is_empty());
    }

    #[tokio::test]
    async fn cascade_bash_on_delete_tombstoned_only_is_clean() {
        let registry = Arc::new(BashHandleRegistry::new());
        let handles_arc = registry.get_or_create(&scope("conv-1")).await;
        let h = {
            let mut g = handles_arc.write().await;
            g.insert(make_handle("conv-1", "b-1", RING_BUFFER_BYTES))
        };
        // Demote so there are no live handles to kill.
        h.transition_to_terminal(
            FinalCause::Exited { exit_code: Some(0) },
            std::time::Duration::from_millis(1),
            phoenix_time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1),
            crate::bash::handle::TOMBSTONE_TAIL_LINES,
        )
        .await;

        let report =
            cascade_bash_on_delete(&registry, &scope("conv-1"), &work_actor("owner"), None).await;
        assert!(report.kill_failures.is_empty());
        assert!(report.live_handle_pgids.is_empty());
        // Registry entry is gone after cascade.
        assert_eq!(registry.scope_count().await, 1);
    }

    /// REQ-BASH-WS-002: when the continuation inherits the SAME `ResourceScopeKey`,
    /// the cascade is a no-op — the handle table and any live processes
    /// survive for the inheritor to peek/wait/kill.
    #[tokio::test]
    async fn cascade_bash_on_delete_skips_when_inheritor_shares_scope() {
        let registry = Arc::new(BashHandleRegistry::new());
        let wt = scope("/tmp/wt-inherit");
        let handles_arc = registry.get_or_create(&wt).await;
        {
            let mut g = handles_arc.write().await;
            g.insert(Handle::new_live(
                wt.clone(),
                HandleId::new("b-1"),
                "cmd for b-1".to_string(),
                None,
                std::path::PathBuf::from("/tmp"),
                12345,
                12345,
                RING_BUFFER_BYTES,
            ));
        }

        // Inheritor resolves to the same scope → skip teardown.
        let report = cascade_bash_on_delete(&registry, &wt, &work_actor("owner"), Some(&wt)).await;
        assert!(report.live_handle_pgids.is_empty());
        assert!(!report.has_failures());
        // The table is preserved and the handle is still reachable.
        assert_eq!(registry.scope_count().await, 1);
        let preserved = registry.get_or_create(&wt).await;
        assert!(preserved.read().await.get(&HandleId::new("b-1")).is_some());
    }

    #[tokio::test]
    async fn cascade_same_scope_inheritor_reports_unregistered_launch_uncertainty() {
        let registry = Arc::new(BashHandleRegistry::new());
        let owner = scope("inherited-unregistered-launch");
        let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
        reservation.mark_unregistered();

        let entry = registry.get_existing(&owner).await.unwrap();
        assert_eq!(
            entry.read().await.admission.pending.load(Ordering::Acquire),
            1
        );
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));
        let report =
            cascade_bash_on_delete(&registry, &owner, &work_actor("owner"), Some(&owner)).await;
        assert_eq!(
            report.scope_uncertainty,
            Some(BashScopeUncertainty::UnregisteredLaunch)
        );
        assert!(report.has_failures());
        assert!(report.live_handle_pids.is_empty());
        assert!(report.live_handle_pgids.is_empty());
        assert!(report.kill_failures.is_empty());
        assert!(report.teardown_generation.is_none());
        assert!(!entry.read().await.teardown_started);
        assert_eq!(
            entry.read().await.admission.pending.load(Ordering::Acquire),
            1
        );
        drop(reservation);
        assert_eq!(
            entry.read().await.admission.pending.load(Ordering::Acquire),
            0
        );
        assert!(registry.reserve_spawn(&owner).await.is_err());
    }

    #[tokio::test]
    async fn unregistered_launch_retains_pending_reservation_until_settlement() {
        let registry = Arc::new(BashHandleRegistry::new());
        let owner = scope("pending-unregistered-launch");
        let mut reservation = registry.reserve_spawn(&owner).await.unwrap();
        reservation.mark_unregistered();

        let retirement = registry.begin_retirement(&owner);
        tokio::pin!(retirement);
        assert!(phoenix_time::timer::timeout(
            std::time::Duration::from_millis(10),
            &mut retirement
        )
        .await
        .is_err());
        drop(reservation);
        let permit = phoenix_time::timer::timeout(std::time::Duration::from_secs(1), retirement)
            .await
            .expect("settled reservation must release owner teardown");
        let outcome = registry.complete_retirement(&permit).await;
        assert_eq!(
            outcome.report().scope_uncertainty,
            Some(BashScopeUncertainty::UnregisteredLaunch)
        );
        assert!(outcome.report().live_handle_pgids.is_empty());
    }

    /// A continuation that resolves to a DIFFERENT scope does not preserve;
    /// teardown proceeds exactly as the no-inheritor case.
    #[tokio::test]
    async fn cascade_bash_on_delete_tears_down_when_inheritor_differs() {
        let registry = Arc::new(BashHandleRegistry::new());
        let wt = scope("/tmp/wt-deleted");
        let other = scope("conv-other");
        let _ = registry.get_or_create(&wt).await;

        let report =
            cascade_bash_on_delete(&registry, &wt, &work_actor("owner"), Some(&other)).await;
        assert!(report.kill_failures.is_empty());
        assert_eq!(registry.scope_count().await, 1);
    }

    /// REQ-WSUI-007: the cascade teardown path (handle table actually
    /// removed) must publish a `BashLifecycleEvent` for the scope so the
    /// work-scope bridge re-broadcasts the now-empty inventory. Without
    /// this, a scope with no concurrent tmux/browser change leaves the
    /// collapsed work-scope badge showing the killed handles.
    #[tokio::test]
    async fn cascade_bash_on_delete_emits_lifecycle_on_teardown() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let registry = Arc::new(BashHandleRegistry::with_lifecycle_sink(Some(tx)));
        let s = scope("conv-teardown");
        let handles_arc = registry.get_or_create(&s).await;
        {
            let mut g = handles_arc.write().await;
            g.insert(make_handle("conv-teardown", "b-1", RING_BUFFER_BYTES));
        }

        let _ = cascade_bash_on_delete(&registry, &s, &work_actor("owner"), None).await;

        let evt = rx.try_recv().expect("teardown must emit a lifecycle edge");
        assert_eq!(evt.owner, s);
        assert_eq!(evt.handle_id, None);
        assert_eq!(evt.terminal_effect, Some(BashTerminalEffect::InventoryOnly));
        assert!(rx.try_recv().is_err(), "exactly one edge per teardown");
    }

    /// The preserved early-return path (inheritor shares the scope) must
    /// NOT emit — nothing changed, so a refreshed broadcast would be a
    /// phantom edge.
    #[tokio::test]
    async fn cascade_bash_on_delete_no_lifecycle_on_preserved_path() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let registry = Arc::new(BashHandleRegistry::with_lifecycle_sink(Some(tx)));
        let wt = scope("/tmp/wt-preserve-no-emit");
        let _ = registry.get_or_create(&wt).await;

        let _ = cascade_bash_on_delete(&registry, &wt, &work_actor("owner"), Some(&wt)).await;

        assert!(
            rx.try_recv().is_err(),
            "preserved path must not emit a lifecycle edge"
        );
    }

    /// A cascade against a scope with no handle table (nothing removed)
    /// must not emit — there is no stale inventory to refresh.
    #[tokio::test]
    async fn cascade_bash_on_delete_no_lifecycle_when_no_entry() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let registry = Arc::new(BashHandleRegistry::with_lifecycle_sink(Some(tx)));

        let _ = cascade_bash_on_delete(
            &registry,
            &scope("never-existed"),
            &work_actor("owner"),
            None,
        )
        .await;

        assert!(
            rx.try_recv().is_err(),
            "no-entry cascade must not emit a lifecycle edge"
        );
    }

    #[tokio::test]
    async fn retirement_snapshots_all_live_handles_and_fences_the_empty_table() {
        let registry = BashHandleRegistry::new();
        let owner = scope("conv-1");
        let handles = registry.get_or_create(&owner).await;
        {
            let mut table = handles.write().await;
            for (id, pid) in [("b-1", 12345), ("b-2", 12346)] {
                table.insert(make_handle_with_identity(
                    "conv-1",
                    id,
                    id,
                    pid,
                    u32::try_from(pid).unwrap(),
                    RING_BUFFER_BYTES,
                ));
            }
        }
        let permit = registry.begin_retirement(&owner).await;
        let mut pgids: Vec<_> = permit.exact_process_groups.iter().map(|t| t.pgid).collect();
        pgids.sort_unstable();
        assert_eq!(pgids, vec![12345, 12346]);
        assert_eq!(permit.removed_handles.len(), 2);
        assert!(registry.owner_handles(&owner).await.is_empty());
        assert!(matches!(
            registry.reserve_spawn(&owner).await,
            Err(BashHandleError::SpawnFenced)
        ));
        assert_eq!(registry.scope_count().await, 1);
    }

    #[tokio::test]
    async fn retirement_stops_signaling_after_the_first_failure() {
        let handles = vec![
            make_handle_with_identity("owner", "first", "first", 41, 41, RING_BUFFER_BYTES),
            make_handle_with_identity("owner", "second", "second", 42, 42, RING_BUFFER_BYTES),
        ];
        let mut calls = Vec::new();
        let mut report = CascadeBashReport::default();
        signal_retirement_handles(&handles, &mut report, SignalFailurePolicy::Stop, |handle| {
            calls.push(handle.handle_id.as_str().to_owned());
            std::future::ready(Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "signal denied",
            )))
        })
        .await;
        assert_eq!(calls, vec!["first"]);
        assert_eq!(report.kill_failures.len(), 1);
        assert_eq!(report.kill_failures[0].0, 41);
        assert!(report.kill_failures[0].1.contains("signal denied"));
    }

    #[tokio::test]
    async fn hard_delete_attempts_every_handle_even_after_signal_failure() {
        let handles = vec![
            make_handle_with_identity("owner", "first", "first", 41, 41, RING_BUFFER_BYTES),
            make_handle_with_identity("owner", "second", "second", 42, 42, RING_BUFFER_BYTES),
        ];
        let mut calls = Vec::new();
        let mut report = CascadeBashReport::default();
        signal_retirement_handles(
            &handles,
            &mut report,
            SignalFailurePolicy::Continue,
            |handle| {
                calls.push(handle.handle_id.as_str().to_owned());
                std::future::ready(Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "signal denied",
                )))
            },
        )
        .await;
        assert_eq!(calls, vec!["first", "second"]);
        assert_eq!(
            report
                .kill_failures
                .iter()
                .map(|(pid, _)| *pid)
                .collect::<Vec<_>>(),
            vec![41, 42]
        );
    }

    #[tokio::test]
    async fn retirement_signals_every_live_handle_when_all_signals_succeed() {
        let handles = vec![
            make_handle_with_identity("owner", "first", "first", 41, 41, RING_BUFFER_BYTES),
            make_handle_with_identity("owner", "second", "second", 42, 42, RING_BUFFER_BYTES),
        ];
        let mut calls = Vec::new();
        let mut report = CascadeBashReport::default();
        signal_retirement_handles(&handles, &mut report, SignalFailurePolicy::Stop, |handle| {
            calls.push(handle.handle_id.as_str().to_owned());
            std::future::ready(Ok(()))
        })
        .await;
        assert_eq!(calls, vec!["first", "second"]);
        assert!(report.kill_failures.is_empty());
    }

    #[tokio::test]
    async fn stable_resource_identity_uses_launch_identity_not_handle_pointer_or_pgid() {
        let a = make_handle_with_identity(
            "conv-ident",
            "b-same",
            "launch-a",
            777,
            1234,
            RING_BUFFER_BYTES,
        );
        let b = make_handle_with_identity(
            "conv-ident",
            "b-same",
            "launch-b",
            777,
            1234,
            RING_BUFFER_BYTES,
        );
        assert_ne!(a.stable_resource_identity(), b.stable_resource_identity());
        assert_ne!(a.launch_identity, b.launch_identity);
    }

    #[tokio::test]
    async fn snapshot_live_process_groups_carries_launch_identity_and_stable_resource_identity() {
        let registry = BashHandleRegistry::new();
        let owner = scope("conv-live-ident");
        registry
            .register_existing_handle(
                &owner,
                make_handle_with_identity(
                    "conv-live-ident",
                    "b-live",
                    "launch-live",
                    4444,
                    5444,
                    RING_BUFFER_BYTES,
                ),
            )
            .await;

        let groups = registry.snapshot_live_process_groups().await;
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].handle_id, HandleId::new("b-live"));
        assert_eq!(
            groups[0].launch_identity,
            launch_identity(5444, "launch-live")
        );
        assert_eq!(
            groups[0].stable_resource_identity(),
            "handle:b-live:launch:pid:5444:start:544400:launch:launch-live"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    #[allow(clippy::similar_names)]
    async fn stale_retirement_permit_does_not_kill_replacement_process_group() {
        use std::os::unix::process::CommandExt as _;
        use std::process::Stdio;

        fn spawn_sleep() -> std::process::Child {
            let mut cmd = std::process::Command::new("sleep");
            cmd.arg("60");
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::null());
            cmd.stderr(Stdio::null());
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setpgid(0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            cmd.spawn().expect("spawn sleep")
        }

        let registry = Arc::new(BashHandleRegistry::new());
        let owner = scope("conv-replacement");

        let mut stale_child = spawn_sleep();
        #[allow(clippy::cast_possible_wrap)]
        let stale_pgid = stale_child.id() as i32;
        let stale_pid = stale_child.id();
        registry
            .register_existing_handle(
                &owner,
                Handle::new_live(
                    owner.clone(),
                    HandleId::new("b-stale"),
                    "sleep 60".to_string(),
                    None,
                    std::path::PathBuf::from("/tmp"),
                    stale_pgid,
                    stale_pid,
                    RING_BUFFER_BYTES,
                ),
            )
            .await;

        let stale = registry.begin_retirement(&owner).await;
        assert!(
            registry
                .reopen_spawn_admission(&owner, stale.generation())
                .await
        );

        let mut replacement_child = spawn_sleep();
        #[allow(clippy::cast_possible_wrap)]
        let replacement_pgid = replacement_child.id() as i32;
        let replacement_pid = replacement_child.id();
        registry
            .register_existing_handle(
                &owner,
                Handle::new_live(
                    owner.clone(),
                    HandleId::new("b-replacement"),
                    "sleep 60".to_string(),
                    None,
                    std::path::PathBuf::from("/tmp"),
                    replacement_pgid,
                    replacement_pid,
                    RING_BUFFER_BYTES,
                ),
            )
            .await;

        let current = registry.begin_retirement(&owner).await;
        assert_ne!(
            stale.exact_process_groups[0].stable_resource_identity(),
            current.exact_process_groups[0].stable_resource_identity(),
            "replacement must get a distinct durable identity even if a later process reuses fields"
        );
        let stale_outcome = registry.complete_retirement(&stale).await;
        assert!(matches!(
            stale_outcome,
            BashRetirementOutcome::StaleGeneration(_)
        ));
        assert!(
            replacement_child
                .try_wait()
                .expect("try_wait replacement")
                .is_none(),
            "stale permit must not kill any process group once a newer fence exists"
        );
        assert!(
            replacement_child
                .try_wait()
                .expect("try_wait replacement")
                .is_none(),
            "stale permit must not kill replacement process group"
        );

        let current_outcome = registry.complete_retirement(&current).await;
        assert!(matches!(
            current_outcome,
            BashRetirementOutcome::Retired(_) | BashRetirementOutcome::AbsenceVerified(_)
        ));
        #[cfg(target_os = "linux")]
        {
            let replacement_status = replacement_child.wait().expect("wait replacement");
            assert_eq!(
                std::os::unix::process::ExitStatusExt::signal(&replacement_status),
                Some(libc::SIGKILL),
                "current permit must stop its exact removed handle"
            );
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert!(replacement_child
                .try_wait()
                .expect("try_wait replacement")
                .is_none());
            unsafe {
                let _ = libc::kill(replacement_pgid, libc::SIGKILL);
            }
            let _ = replacement_child.wait();
        }
        unsafe {
            let _ = libc::kill(stale_pgid, libc::SIGKILL);
        }
        let _ = stale_child.wait();
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::similar_names)] // pgid/pid mirror spec field names
    async fn cascade_bash_on_delete_fails_closed_for_live_process_group() {
        // Spawn a real `sleep` in its own process group, register a
        // matching Handle, and verify the cascade SIGKILLs it. We then
        // `wait()` on the child (which reaps the zombie) and assert the
        // exit status reflects a SIGKILL termination — the process
        // outliving the cascade would have it still in `Running` state
        // and `try_wait()` would return Ok(None).
        use std::os::unix::process::CommandExt as _;
        use std::process::Stdio;

        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("60");
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(|| {
                // Become own process group leader so kill(-pgid, …) hits
                // exactly this child (REQ-BASH-007 setpgid contract).
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().expect("spawn sleep");
        let pid = child.id();
        // The child is its own process group leader, so the group id
        // equals the pid. Cast width is a `u32` -> `i32` conversion;
        // pids small enough to be valid here never overflow `i32`.
        #[allow(clippy::cast_possible_wrap, clippy::similar_names)]
        let pgid = pid as i32;

        // Verify the process is alive before the cascade runs.
        assert!(
            child.try_wait().expect("try_wait").is_none(),
            "subprocess must be running before cascade"
        );

        let registry = Arc::new(BashHandleRegistry::new());
        let real_scope = scope("conv-real");
        let handles_arc = registry.get_or_create(&real_scope).await;
        {
            let mut g = handles_arc.write().await;
            let process = phoenix_core::process_identity::current_process_identity(pid)
                .expect("capture real child identity");
            let h = Handle::new_live_for_actor_with_owner_and_launch_identity(
                real_scope.clone(),
                HandleId::new("b-1"),
                BashLaunchIdentity {
                    process,
                    launch_uuid: "owned-real-child".to_string(),
                },
                "system".to_string(),
                phoenix_core::work_scope::ResourceAuthority::Work,
                "sleep 60".to_string(),
                None,
                std::path::PathBuf::from("."),
                pgid,
                pid,
                RING_BUFFER_BYTES,
            );
            g.insert(h);
        }

        let report =
            cascade_bash_on_delete(&registry, &real_scope, &work_actor("owner"), None).await;
        assert!(report.live_handle_pgids.contains(&pgid));
        #[cfg(target_os = "linux")]
        {
            assert!(report.kill_failures.is_empty(), "{report:?}");
            let status = child.wait().expect("reap signaled child");
            assert_eq!(
                std::os::unix::process::ExitStatusExt::signal(&status),
                Some(libc::SIGKILL)
            );
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert!(!report.kill_failures.is_empty(), "{report:?}");
            assert!(child.try_wait().expect("try_wait").is_none());
            unsafe {
                let _ = libc::kill(pgid, libc::SIGKILL);
            }
            let _ = child.wait();
        }
        assert_eq!(registry.scope_count().await, 1);
    }
}
