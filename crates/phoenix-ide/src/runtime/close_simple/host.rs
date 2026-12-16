//! Production Close entry point: resolves the aggregate, adapts the runtime's
//! process registries and the host writer detectors, runs the core, and moves
//! a closed aggregate to History (REQ-WL-002b, REQ-WL-002f, REQ-BED-029).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use phoenix_core::domain::close::ProductConversationId;
use phoenix_core::domain::work_scope_inventory::{BrowserSessionLiveness, TmuxServerStatus};
use phoenix_core::work_scope::{
    EffectiveResourceAccess, ResourceScopeKey, WorkScopeId, WorkScopeRetirementPrecondition,
};
use phoenix_db::{
    ProjectManagedRetirementTarget, RerunnableCloseFinish, RerunnableCloseLookup,
    RerunnableCloseTarget,
};
use phoenix_tools::bash::registry::{BashRetirementOutcome, BashTeardownGeneration};

use super::{
    Blocker, BlockerKind, CloseOutcome, OwnedProcesses, RunningOwnedProcess, WorktreeTarget,
    WriterEvidence, WriterProbe,
};
use crate::db::Conversation;
use crate::runtime::creation_worker::{
    validate_project_managed_retirement_target, RepositoryMutationLock,
};
use crate::runtime::RuntimeManager;

/// The success text recorded in the transcript and returned to the caller.
pub(crate) fn closed_message(deleted_worktrees: usize) -> String {
    let deleted = match deleted_worktrees {
        0 => "there was no worktree, so nothing was deleted".to_string(),
        1 => "the worktree was deleted".to_string(),
        n => format!("its {n} worktrees were deleted"),
    };
    format!(
        "Closed: owned processes were stopped and {deleted}. This conversation is now in History."
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CloseResult {
    Closed {
        deleted_worktrees: usize,
    },
    AlreadyClosed,
    Blocked {
        blockers: Vec<Blocker>,
        running_owned_processes: Vec<RunningOwnedProcess>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CloseError {
    #[error("ProductConversation {0} was not found")]
    NotFound(String),
    #[error("Close storage failed: {0}")]
    Storage(String),
}

/// One attached `WorkScope` with the participant whose authority stops its processes.
struct ScopeExecution {
    key: ResourceScopeKey,
    actor: EffectiveResourceAccess,
    conversation: Conversation,
}

enum CloseFinish<'a> {
    Normal,
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    Fixture(&'a [phoenix_db::ManagedRootRetirementReceipt]),
    #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
    _Lifetime(std::marker::PhantomData<&'a ()>),
}

enum CloseAdmission {
    Normal,
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    Fixture(PathBuf),
}

impl RuntimeManager {
    /// Run one complete Close for `product`. `caller_transcript_id` is the
    /// transcript whose running tool call requested Close; its own turn is not
    /// treated as work that blocks Close.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn close_product_conversation(
        self: &Arc<Self>,
        caller_transcript_id: &str,
        product: &ProductConversationId,
    ) -> Result<CloseResult, CloseError> {
        self.close_product_conversation_inner(caller_transcript_id, product, CloseAdmission::Normal)
            .await
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) async fn close_product_conversation_fixture(
        self: &Arc<Self>,
        caller_transcript_id: &str,
        product: &ProductConversationId,
        temp: &tempfile::TempDir,
    ) -> Result<CloseResult, CloseError> {
        self.close_product_conversation_inner(
            caller_transcript_id,
            product,
            CloseAdmission::Fixture(temp.path().to_path_buf()),
        )
        .await
    }

    #[allow(clippy::too_many_lines)]
    async fn close_product_conversation_inner(
        self: &Arc<Self>,
        caller_transcript_id: &str,
        product: &ProductConversationId,
        admission: CloseAdmission,
    ) -> Result<CloseResult, CloseError> {
        #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
        let _ = &admission;
        let gate = self.conversation_admission(product.as_str()).await;
        let _serialized = gate.lock().await;
        let target = match self.db().rerunnable_close_target(product).await {
            Ok(RerunnableCloseLookup::Open(target)) => target,
            Ok(RerunnableCloseLookup::History) => return Ok(CloseResult::AlreadyClosed),
            Err(crate::db::DbError::CloseFoundationNotFound(_)) => {
                return Err(CloseError::NotFound(product.to_string()))
            }
            Err(error) => return Err(CloseError::Storage(error.to_string())),
        };
        // Held for the whole Close: no message, steer, or automation can start a
        // turn in a participant between the busy check and History.
        let _product_messages = self.lock_product_message_admission(product.as_str()).await;
        let mut acceptance_order = target.participant_ids.clone();
        acceptance_order.sort();
        let mut acceptance = Vec::with_capacity(acceptance_order.len());
        for id in &acceptance_order {
            acceptance.push(self.lock_message_acceptance(id).await);
        }
        let participants = self.close_participants(&target).await?;
        let mut blockers = self
            .working_participants(&participants, caller_transcript_id)
            .await?;
        blockers.extend(target.creating_ids.iter().map(|id| Blocker {
            scope: String::new(),
            kind: BlockerKind::ConversationWorking,
            item: id.clone(),
            detail: Some("the conversation is still being created".into()),
        }));
        let scopes = self.scope_executions(&target, &participants).await?;
        let mut worktrees = Vec::new();
        let mut managed_targets = Vec::new();
        for scope in &target.scopes {
            if scope.managed_roots.is_empty() {
                if let Some(original) = &scope.worktree_path {
                    match worktree_target(scope.scope.as_str(), original) {
                        Ok(worktree) => worktrees.push(worktree),
                        Err(blocker) => blockers.push(blocker),
                    }
                }
            }
            for (ordinal, witness) in &scope.managed_roots {
                let original = PathBuf::from(&witness.destination);
                match worktree_target(scope.scope.as_str(), &original) {
                    Ok(worktree) => {
                        if let Some(existing) =
                            worktrees.iter().find(|item| item.original == original)
                        {
                            if existing.scope != worktree.scope {
                                blockers.push(managed_target_blocker(scope.scope.as_str(), &original,
                                    format!("managed root ordinal {ordinal} conflicts with another scope")));
                            }
                        } else {
                            worktrees.push(worktree);
                        }
                        managed_targets.push(ManagedCloseTarget {
                            scope: scope.scope.clone(),
                            ordinal: *ordinal,
                            witness: witness.clone(),
                        });
                    }
                    Err(blocker) => blockers.push(blocker),
                }
            }
        }
        let processes = Arc::new(HostProcesses {
            runtime: Arc::clone(self),
            handle: tokio::runtime::Handle::current(),
            scopes,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            fixture_retirement: matches!(&admission, CloseAdmission::Fixture(_)),
            #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
            fixture_retirement: false,
            stopped: Mutex::new(Vec::new()),
        });
        if !blockers.is_empty() {
            let inspected = worktrees.clone();
            let mut inspected =
                tokio::task::spawn_blocking(move || super::inspect_targets(&inspected))
                    .await
                    .map_err(|error| CloseError::Storage(error.to_string()))?;
            blockers.append(&mut inspected);
            return Ok(CloseResult::Blocked {
                blockers,
                running_owned_processes: processes.running_async().await,
            });
        }
        // Never pass managed roots to ordinary Close. Repository locks alone do not
        // pin checkout identity through the move/delete boundary.
        if !managed_targets.is_empty() {
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            if let CloseAdmission::Fixture(temp) = &admission {
                require_fixture_scope_exclusion()?;
                if managed_targets.len() != 1
                    || worktrees.len() != 1
                    || !processes.running_async().await.is_empty()
                {
                    return Err(CloseError::Storage(
                        "fixture requires one managed root and no live owned resources".into(),
                    ));
                }
                let temp = temp.clone();
                let core_processes = Arc::clone(&processes);
                let result = tokio::task::spawn_blocking(move || {
                    let plan = ValidatedManagedPlan::acquire(managed_targets).map_err(|error| {
                        fixture_retirement::RetirementFailure {
                            error: std::io::Error::other(format!("{error:?}")),
                            effect_possible: false,
                        }
                    })?;
                    let receipt =
                        fixture_retirement::retire_fresh(&plan, &temp, core_processes.as_ref())?;
                    Ok::<_, fixture_retirement::RetirementFailure>((plan, receipt))
                })
                .await
                .map_err(|error| CloseError::Storage(error.to_string()))?;
                let (plan, receipt) = match result {
                    Ok(result) => result,
                    Err(failure) => {
                        if !failure.effect_possible {
                            processes
                                .reopen_bash_admission_after_fixture_pre_effect()
                                .await;
                        }
                        return Err(CloseError::Storage(failure.error.to_string()));
                    }
                };
                self.finish_close_fixture(product, &target, &processes, &[receipt])
                    .await?;
                drop(plan);
                drop(acceptance);
                return Ok(CloseResult::Closed {
                    deleted_worktrees: 1,
                });
            }
            let blockers =
                tokio::task::spawn_blocking(move || {
                    match ValidatedManagedPlan::acquire(managed_targets) {
                        Ok(plan) => plan.retirement_blockers(),
                        Err(blocker) => vec![blocker],
                    }
                })
                .await
                .map_err(|error| CloseError::Storage(error.to_string()))?;
            return Ok(CloseResult::Blocked {
                blockers,
                running_owned_processes: processes.running_async().await,
            });
        }
        let core_processes = Arc::clone(&processes);
        let outcome = match tokio::task::spawn_blocking(move || {
            super::close_worktrees(&worktrees, core_processes.as_ref(), &HostWriterProbe)
        })
        .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                processes.reopen_after_blocked().await;
                return Err(CloseError::Storage(error.to_string()));
            }
        };
        match outcome {
            CloseOutcome::Blocked {
                blockers,
                running_owned_processes,
            } => {
                processes.reopen_after_blocked().await;
                Ok(CloseResult::Blocked {
                    blockers,
                    running_owned_processes,
                })
            }
            CloseOutcome::Closed { deleted_worktrees } => {
                if let Err(error) = self
                    .finish_close(product, &target, deleted_worktrees, &processes)
                    .await
                {
                    processes.reopen_after_blocked().await;
                    return Err(error);
                }
                drop(acceptance);
                Ok(CloseResult::Closed { deleted_worktrees })
            }
        }
    }

    /// A participant other than the caller with a running or accepted durable turn.
    /// A `Terminal` participant can run nothing: a turn row it still owns was
    /// left behind when it was terminalized.
    async fn working_participants(
        &self,
        participants: &[Conversation],
        caller: &str,
    ) -> Result<Vec<Blocker>, CloseError> {
        let repository = self.db().workflow_repository();
        let mut blockers = Vec::new();
        for participant in participants.iter().filter(|p| p.id != caller) {
            if matches!(participant.state, crate::state_machine::ConvState::Terminal) {
                continue;
            }
            let active_turn = repository
                .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
                    participant.id.clone(),
                ))
                .await
                .map_err(|error| CloseError::Storage(error.to_string()))?
                .is_some();
            if participant.state.is_busy() || active_turn {
                blockers.push(Blocker {
                    scope: participant
                        .attached_work_scope_id
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                    kind: BlockerKind::ConversationWorking,
                    item: participant.id.clone(),
                    detail: Some("a turn is running; stop it, then request Close again".into()),
                });
            }
        }
        Ok(blockers)
    }

    async fn close_participants(
        &self,
        target: &RerunnableCloseTarget,
    ) -> Result<Vec<Conversation>, CloseError> {
        let mut participants = Vec::with_capacity(target.participant_ids.len());
        for id in &target.participant_ids {
            participants.push(
                self.db()
                    .get_conversation(id)
                    .await
                    .map_err(|error| CloseError::Storage(error.to_string()))?,
            );
        }
        Ok(participants)
    }

    async fn scope_executions(
        &self,
        target: &RerunnableCloseTarget,
        participants: &[Conversation],
    ) -> Result<Vec<ScopeExecution>, CloseError> {
        let mut executions = Vec::new();
        for scope in &target.scopes {
            let Some(conversation) = participants.iter().find(|participant| {
                participant.attached_work_scope_id.as_ref() == Some(&scope.scope)
            }) else {
                continue;
            };
            let resolved =
                crate::resource_authority::resolve_resource_authority(self.db(), conversation)
                    .await
                    .map_err(|error| CloseError::Storage(error.to_string()))?;
            executions.push(ScopeExecution {
                key: resolved.scope,
                actor: resolved.actor,
                conversation: conversation.clone(),
            });
        }
        Ok(executions)
    }

    async fn finish_close(
        &self,
        product: &ProductConversationId,
        target: &RerunnableCloseTarget,
        deleted_worktrees: usize,
        processes: &HostProcesses,
    ) -> Result<(), CloseError> {
        self.finish_close_inner(
            product,
            target,
            deleted_worktrees,
            processes,
            CloseFinish::Normal,
        )
        .await
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    async fn finish_close_fixture(
        &self,
        product: &ProductConversationId,
        target: &RerunnableCloseTarget,
        processes: &HostProcesses,
        receipts: &[phoenix_db::ManagedRootRetirementReceipt],
    ) -> Result<(), CloseError> {
        self.finish_close_inner(
            product,
            target,
            1,
            processes,
            CloseFinish::Fixture(receipts),
        )
        .await
    }

    async fn finish_close_inner(
        &self,
        product: &ProductConversationId,
        target: &RerunnableCloseTarget,
        deleted_worktrees: usize,
        processes: &HostProcesses,
        finish_mode: CloseFinish<'_>,
    ) -> Result<(), CloseError> {
        let mut proofs = Vec::with_capacity(target.scopes.len());
        for scope in &target.scopes {
            let resource_scope = ResourceScopeKey::Work(scope.scope.clone());
            let inventory = phoenix_tools::work_scope_inventory::assemble_inventory(
                &resource_scope,
                None,
                true,
                self.bash_handles(),
                self.tmux_registry(),
                self.browser_sessions(),
            )
            .await;
            let terminal_live = self.terminals.get(&resource_scope).is_some();
            let bash_live = inventory.bash.iter().any(|handle| handle.state.is_live());
            let tmux_live = inventory
                .tmux
                .is_some_and(|tmux| tmux.status != TmuxServerStatus::Gone);
            let browser_live = inventory
                .browser
                .is_some_and(|browser| browser.state != BrowserSessionLiveness::TornDown);
            if bash_live || tmux_live || terminal_live || browser_live {
                if matches!(&finish_mode, CloseFinish::Normal) {
                    processes.reopen_after_blocked().await;
                }
                return Err(CloseError::Storage(format!(
                    "runtime resource remains live in WorkScope {} after Close stop",
                    scope.scope
                )));
            }
            proofs.push(
                WorkScopeRetirementPrecondition::after_runtime_inventory_found_no_live_resource(
                    scope.scope.clone(),
                ),
            );
        }
        let finish = match finish_mode {
            #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
            CloseFinish::_Lifetime(_) => unreachable!(),
            CloseFinish::Normal => {
                self.db()
                    .finish_rerunnable_close_with_retirement(
                        product,
                        target,
                        proofs,
                        &closed_message(deleted_worktrees),
                    )
                    .await
            }
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            CloseFinish::Fixture(receipts) => {
                self.db()
                    .finish_rerunnable_close_with_managed_receipts_for_fixture(
                        product,
                        target,
                        proofs,
                        receipts,
                        &closed_message(deleted_worktrees),
                    )
                    .await
            }
        }
        .map_err(|error| CloseError::Storage(error.to_string()))?;
        let RerunnableCloseFinish::Closed {
            archived_conversation_ids,
        } = finish
        else {
            return Ok(());
        };
        let mut broadcasters = Vec::new();
        for id in archived_conversation_ids {
            if let Some(broadcaster) = self.existing_conversation_broadcaster(&id).await {
                broadcasters.push(broadcaster);
            }
        }
        publish_archived(broadcasters);
        Ok(())
    }
}

fn managed_target_blocker(scope: &str, path: &Path, detail: String) -> Blocker {
    Blocker {
        scope: scope.to_string(),
        kind: BlockerKind::InspectionIncomplete,
        item: path.display().to_string(),
        detail: Some(detail),
    }
}

struct ManagedCloseTarget {
    scope: WorkScopeId,
    ordinal: i64,
    witness: ProjectManagedRetirementTarget,
}

impl ManagedCloseTarget {
    fn canonical_repository(&self) -> Result<PathBuf, Blocker> {
        std::fs::canonicalize(&self.witness.repository).map_err(|error| {
            managed_target_blocker(
                self.scope.as_str(),
                Path::new(&self.witness.repository),
                format!(
                    "managed root ordinal {} repository cannot be resolved: {error}",
                    self.ordinal
                ),
            )
        })
    }
}

/// Owns every guard used to validate these witnesses. This is not retirement authority.
struct ValidatedManagedPlan {
    roots: Vec<(ManagedCloseTarget, PathBuf)>,
    locks: BTreeMap<PathBuf, RepositoryMutationLock>,
}

#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
struct FreshManagedRetirementWitness {
    scope: WorkScopeId,
    ordinal: i64,
    root: ProjectManagedRetirementTarget,
    guard: PathBuf,
    admin: PathBuf,
    admin_identity: phoenix_db::project_root_capture::DirectoryIdentity,
    backlink: String,
}

impl ValidatedManagedPlan {
    fn acquire(targets: Vec<ManagedCloseTarget>) -> Result<Self, Blocker> {
        let plan = Self::acquire_locks(targets)?;
        plan.validate_originals()?;
        Ok(plan)
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn acquire_moved_state(targets: Vec<ManagedCloseTarget>) -> Result<Self, Blocker> {
        let plan = Self::acquire_locks(targets)?;
        plan.validate_moved_state()?;
        Ok(plan)
    }

    fn acquire_locks(targets: Vec<ManagedCloseTarget>) -> Result<Self, Blocker> {
        // Bind each root before acquiring locks; drifting to *another* repository
        // in this same plan must fail just like drifting to an unlocked repository.
        let mut roots = Vec::with_capacity(targets.len());
        for target in targets {
            let repository = target.canonical_repository()?;
            roots.push((target, repository));
        }
        let repositories: BTreeSet<_> = roots.iter().map(|(_, repository)| repository).collect();
        let mut locks = BTreeMap::new();
        for repository in repositories {
            let lock = RepositoryMutationLock::acquire(repository)
                .map_err(|(error, _)| managed_target_blocker("", repository, error))?;
            locks.insert(repository.clone(), lock);
        }
        let plan = Self { roots, locks };
        for (target, repository, _) in plan.locked_targets() {
            if target.canonical_repository()? != repository {
                return Err(managed_target_blocker(
                    target.scope.as_str(),
                    Path::new(&target.witness.repository),
                    format!(
                        "managed root ordinal {} repository changed while Close acquired locks",
                        target.ordinal
                    ),
                ));
            }
        }
        Ok(plan)
    }

    fn validate_originals(&self) -> Result<(), Blocker> {
        for (target, _, lock) in self.locked_targets() {
            validate_project_managed_retirement_target(lock, &target.witness).map_err(|error| {
                managed_target_blocker(
                    target.scope.as_str(),
                    Path::new(&target.witness.destination),
                    format!(
                        "managed root ordinal {} ownership check failed: {error}",
                        target.ordinal
                    ),
                )
            })?;
        }
        Ok(())
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn validate_moved_state(&self) -> Result<(), Blocker> {
        let fail = |target: &ManagedCloseTarget, detail: String| {
            managed_target_blocker(
                target.scope.as_str(),
                Path::new(&target.witness.destination),
                format!(
                    "managed root ordinal {} moved-state check failed: {detail}",
                    target.ordinal
                ),
            )
        };
        if self.roots.len() != 1 {
            let (target, _) = self.roots.first().ok_or_else(|| Blocker {
                scope: String::new(),
                kind: BlockerKind::InspectionIncomplete,
                item: "managed checkout".into(),
                detail: Some("expected exactly one reobserved moved checkout".into()),
            })?;
            return Err(fail(
                target,
                "expected exactly one reobserved moved checkout".into(),
            ));
        }
        for (target, _, lock) in self.locked_targets() {
            use std::os::unix::fs::OpenOptionsExt;

            let original = Path::new(&target.witness.destination);
            let worktree = worktree_target(target.scope.as_str(), original)
                .map_err(|b| fail(target, format!("{b:?}")))?;
            if super::path_exists(original).map_err(|e| fail(target, e.to_string()))? {
                return Err(fail(target, "original checkout is still present".into()));
            }
            let moved = &worktree.retirement;
            let identity = phoenix_db::project_root_capture::DirectoryIdentity::observe(moved)
                .map_err(|e| fail(target, e.to_string()))?;
            if identity != target.witness.identity {
                return Err(fail(
                    target,
                    "moved checkout identity differs from durable witness".into(),
                ));
            }
            let registration =
                target.witness.registration.as_ref().ok_or_else(|| {
                    fail(target, "durable registration witness is missing".into())
                })?;
            let admin = worktree
                .admin_dir
                .as_ref()
                .ok_or_else(|| fail(target, "Git administrative directory is missing".into()))?;
            let common = lock
                .common_directory()
                .ok_or_else(|| fail(target, "repository lock has no common directory".into()))?;
            let canonical_common =
                std::fs::canonicalize(common).map_err(|e| fail(target, e.to_string()))?;
            let expected = canonical_common
                .join("worktrees")
                .join(registration.admin_name());
            if admin.as_os_str() != expected.as_os_str() {
                return Err(fail(
                    target,
                    "administrative directory path differs from durable slot".into(),
                ));
            }
            let common_dir = std::fs::File::options()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(&canonical_common)
                .map_err(|e| fail(target, e.to_string()))?;
            let worktrees =
                fixture_retirement::directory(&common_dir, std::ffi::OsStr::new("worktrees"))
                    .map_err(|e| fail(target, e.to_string()))?;
            let admin_dir = fixture_retirement::directory(
                &worktrees,
                std::ffi::OsStr::new(registration.admin_name()),
            )
            .map_err(|e| fail(target, e.to_string()))?;
            let admin_identity = fixture_retirement::identity(&admin_dir)
                .map_err(|e| fail(target, e.to_string()))?;
            if &admin_identity != registration.identity() {
                return Err(fail(
                    target,
                    "administrative directory identity differs from durable pair".into(),
                ));
            }
            let (_, backlink) =
                phoenix_core::git::read_worktree_registration_file(&admin.join("gitdir"))
                    .map_err(|e| fail(target, e.to_string()))?;
            let backlink = std::str::from_utf8(&backlink)
                .map_err(|e| fail(target, e.to_string()))?
                .trim_end_matches(['\r', '\n']);
            if Path::new(backlink) != original.join(".git") {
                return Err(fail(
                    target,
                    "administrative backlink differs from durable checkout pair".into(),
                ));
            }
        }
        Ok(())
    }

    fn locked_targets(
        &self,
    ) -> impl Iterator<Item = (&ManagedCloseTarget, &Path, &RepositoryMutationLock)> {
        // `acquire` populates `locks` from exactly these immutable repository keys.
        self.roots
            .iter()
            .map(|(target, repository)| (target, repository.as_path(), &self.locks[repository]))
    }

    #[cfg(test)]
    fn fresh_retirement_witnesses(&self) -> Result<Vec<FreshManagedRetirementWitness>, Blocker> {
        self.locked_targets()
            .map(|(target, _, lock)| {
                let original = Path::new(&target.witness.destination);
                let fail = |detail: String| {
                    managed_target_blocker(target.scope.as_str(), original, detail)
                };
                validate_project_managed_retirement_target(lock, &target.witness).map_err(&fail)?;
                let worktree = worktree_target(target.scope.as_str(), original)?;
                if super::path_exists(&worktree.retirement).map_err(|e| fail(e.to_string()))? {
                    return Err(fail("managed retirement path is occupied".into()));
                }
                let admin = worktree
                    .admin_dir
                    .ok_or_else(|| fail("managed registration is missing".into()))?;
                let metadata =
                    std::fs::symlink_metadata(&admin).map_err(|e| fail(e.to_string()))?;
                if !metadata.file_type().is_dir() {
                    return Err(fail("managed registration is not a directory".into()));
                }
                let identity = phoenix_db::project_root_capture::DirectoryIdentity::observe(&admin)
                    .map_err(|e| fail(e.to_string()))?;
                let (_, backlink) =
                    phoenix_core::git::read_worktree_registration_file(&admin.join("gitdir"))
                        .map_err(|e| fail(e.to_string()))?;
                let backlink = std::str::from_utf8(&backlink)
                    .map_err(|e| fail(e.to_string()))?
                    .trim_end_matches(['\r', '\n']);
                if Path::new(backlink) != original.join(".git") {
                    return Err(fail("managed registration backlink changed".into()));
                }
                Ok(FreshManagedRetirementWitness {
                    scope: target.scope.clone(),
                    ordinal: target.ordinal,
                    root: target.witness.clone(),
                    guard: worktree.retirement,
                    admin,
                    admin_identity: identity,
                    backlink: backlink.to_string(),
                })
            })
            .collect()
    }

    fn retirement_blockers(&self) -> Vec<Blocker> {
        self.locked_targets().map(|(target, _, _)| {
            managed_target_blocker(
                target.scope.as_str(),
                Path::new(&target.witness.destination),
                format!("managed root ordinal {} cannot be retired safely: physical identity is not protected at the move/delete boundary", target.ordinal),
            )
        }).collect()
    }
}

/// Phoenix allocates linked worktrees; a main checkout is never deletable by Close.
fn worktree_target(scope: &str, original: &Path) -> Result<WorktreeTarget, Blocker> {
    let unresolved = |detail: String| Blocker {
        scope: scope.to_string(),
        kind: BlockerKind::InspectionIncomplete,
        item: original.display().to_string(),
        detail: Some(detail),
    };
    let (Some(parent), Some(name)) = (original.parent(), original.file_name()) else {
        return Err(unresolved("worktree path has no parent directory".into()));
    };
    let mut retirement_name = std::ffi::OsString::from(".");
    retirement_name.push(name);
    retirement_name.push(".closing");
    let retirement = parent.join(retirement_name);
    let admin_dir = admin_dir(original, &retirement).map_err(unresolved)?;
    Ok(WorktreeTarget {
        scope: scope.to_string(),
        original: original.to_path_buf(),
        retirement,
        admin_dir,
    })
}

enum LocationProbe {
    Absent,
    ValidWorktree(PathBuf),
    Invalid(String),
}

fn probe_location(location: &Path) -> LocationProbe {
    let metadata = match location.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return LocationProbe::Absent;
        }
        Err(error) => {
            return LocationProbe::Invalid(format!("stat {}: {error}", location.display()));
        }
    };
    if !metadata.is_dir() {
        return LocationProbe::Invalid(format!(
            "{} is not a worktree directory",
            location.display()
        ));
    }
    let dot_git = location.join(".git");
    let dot_git_meta = match dot_git.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) => {
            return LocationProbe::Invalid(format!(
                "{} is not a linked worktree (stat {}: {error})",
                location.display(),
                dot_git.display()
            ));
        }
    };
    if !dot_git_meta.is_file() {
        return LocationProbe::Invalid(format!(
            "{} is not a linked worktree; Close never deletes a repository checkout",
            location.display()
        ));
    }
    let (_, bytes) = match phoenix_core::git::read_worktree_registration_file(&dot_git) {
        Ok(read) => read,
        Err(error) => {
            return LocationProbe::Invalid(format!("read {}: {error}", dot_git.display()));
        }
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            return LocationProbe::Invalid(format!("decode {}: {error}", dot_git.display()));
        }
    };
    let Some(dir) = text.trim().strip_prefix("gitdir: ") else {
        return LocationProbe::Invalid(format!("{} does not name a gitdir", dot_git.display()));
    };
    if dir.is_empty() || dir.contains(['\n', '\r']) {
        return LocationProbe::Invalid(format!(
            "{} does not name a valid gitdir",
            dot_git.display()
        ));
    }
    let dir = PathBuf::from(dir);
    // Canonicalize relative gitdir paths while `location` still exists on disk
    // so `..` segments through `location` survive moving and deleting it.
    let resolved = if dir.is_absolute() {
        dir
    } else {
        super::inspect::canonical_location(&location.join(dir))
    };
    LocationProbe::ValidWorktree(resolved)
}

fn admin_dir(original: &Path, retirement: &Path) -> Result<Option<PathBuf>, String> {
    match (probe_location(original), probe_location(retirement)) {
        // If `original` was recreated as a non-worktree occupant while the real
        // worktree sits at `retirement`, return `retirement`'s admin dir so
        // `inspect_targets` reports both `RetirementPathOccupied` and the
        // occupant's inspection blocker instead of hiding `retirement`.
        (LocationProbe::ValidWorktree(admin), _)
        | (
            LocationProbe::Absent | LocationProbe::Invalid(_),
            LocationProbe::ValidWorktree(admin),
        ) => Ok(Some(admin)),
        (LocationProbe::Invalid(error), _)
        | (LocationProbe::Absent, LocationProbe::Invalid(error)) => Err(error),
        (LocationProbe::Absent, LocationProbe::Absent) => {
            let admin = registration_naming(original)?;
            if admin.is_none() {
                tracing::debug!(
                    worktree = %original.display(),
                    "missing worktree has no Git registration"
                );
            }
            Ok(admin)
        }
    }
}

/// Extract `<repo>` from Phoenix's allocated worktree layout
/// `<repo>/.phoenix/worktrees/<name>`.
fn owning_repository(original: &Path) -> Result<&Path, String> {
    let parent = original.parent();
    let grandparent = parent.and_then(Path::parent);
    let repository = grandparent.and_then(Path::parent);
    match (parent, grandparent, repository) {
        (Some(p), Some(gp), Some(repo))
            if p.file_name().is_some_and(|n| n == "worktrees")
                && gp.file_name().is_some_and(|n| n == ".phoenix")
                && !repo.as_os_str().is_empty() =>
        {
            Ok(repo)
        }
        _ => Err(format!(
            "{} is not under a Phoenix worktree layout (<repo>/.phoenix/worktrees/<name>)",
            original.display()
        )),
    }
}

/// A missing worktree allocated at `<repo>/.phoenix/worktrees/<name>`: find the
/// registration in the repository's common Git directory whose gitdir names it.
/// When `<repo>` itself is absent from disk (`NotFound`), no registration or
/// object store remains at that path. Any still-present or uninspectable
/// repository is an error, never an assumed absence.
fn registration_naming(original: &Path) -> Result<Option<PathBuf>, String> {
    let repository = owning_repository(original)?;
    match super::path_exists(repository) {
        Ok(false) => {
            tracing::debug!(
                worktree = %original.display(),
                repository = %repository.display(),
                "missing worktree's owning repository is absent from disk"
            );
            return Ok(None);
        }
        Err(error) => return Err(format!("stat {}: {error}", repository.display())),
        Ok(true) => {}
    }
    let common = super::inspect::common_dir(repository)?;
    let expected = super::inspect::canonical_location(&original.join(".git"));
    let worktrees_dir = common.join("worktrees");
    let entries = match std::fs::read_dir(&worktrees_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read {}: {error}", worktrees_dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|error| format!("read {}: {error}", worktrees_dir.display()))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("stat {}: {error}", entry.path().display()))?;
        if !file_type.is_dir() {
            continue;
        }
        let admin = entry.path();
        let gitdir_file = admin.join("gitdir");
        let gitdir = match phoenix_core::git::read_worktree_registration_file(&gitdir_file) {
            Ok((_, bytes)) => String::from_utf8(bytes)
                .map_err(|error| format!("decode {}: {error}", gitdir_file.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("read {}: {error}", gitdir_file.display())),
        };
        let recorded = Path::new(gitdir.trim());
        let resolved = if recorded.is_absolute() {
            recorded.to_path_buf()
        } else {
            admin.join(recorded)
        };
        if super::inspect::canonical_location(&resolved) == expected {
            return Ok(Some(admin));
        }
    }
    Ok(None)
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
fn require_fixture_scope_exclusion() -> Result<(), CloseError> {
    Err(CloseError::Storage(
        "fixture scope exclusion is not established".into(),
    ))
}

fn fixture_teardown_report(
    outcome: BashRetirementOutcome,
) -> Result<phoenix_tools::bash::registry::CascadeBashReport, ()> {
    match outcome {
        BashRetirementOutcome::Retired(report) | BashRetirementOutcome::AbsenceVerified(report) => {
            Ok(report)
        }
        BashRetirementOutcome::StaleGeneration(_) => Err(()),
    }
}

struct HostProcesses {
    runtime: Arc<RuntimeManager>,
    handle: tokio::runtime::Handle,
    scopes: Vec<ScopeExecution>,
    fixture_retirement: bool,
    stopped: Mutex<Vec<(ResourceScopeKey, Option<BashTeardownGeneration>)>>,
}

impl HostProcesses {
    async fn running_async(&self) -> Vec<RunningOwnedProcess> {
        let runtime = &self.runtime;
        let mut running = Vec::new();
        for scope in &self.scopes {
            let inventory = phoenix_tools::work_scope_inventory::assemble_inventory(
                &scope.key,
                None,
                true,
                runtime.bash_handles(),
                runtime.tmux_registry(),
                runtime.browser_sessions(),
            )
            .await;
            let name = scope.key.to_string();
            let entry = |kind: &str, identity: String| RunningOwnedProcess {
                scope: name.clone(),
                kind: kind.into(),
                identity,
            };
            for handle in inventory
                .bash
                .iter()
                .filter(|handle| handle.state.is_live())
            {
                running.push(entry(
                    "bash",
                    format!("{}: {}", handle.handle_id, handle.cmd),
                ));
            }
            if inventory
                .tmux
                .is_some_and(|tmux| tmux.status != TmuxServerStatus::Gone)
            {
                running.push(entry("tmux", "tmux server".into()));
            }
            if runtime.terminals.get(&scope.key).is_some() {
                running.push(entry("terminal", "terminal session".into()));
            }
            if inventory
                .browser
                .is_some_and(|browser| browser.state != BrowserSessionLiveness::TornDown)
            {
                running.push(entry("browser", "browser session".into()));
            }
        }
        running
    }

    async fn stop_async(&self) -> Result<(), String> {
        let runtime = &self.runtime;
        let mut failures = Vec::new();
        for scope in &self.scopes {
            let bash = if self.fixture_retirement {
                let Some(fence) = runtime.bash_handles().try_begin_teardown(&scope.key).await
                else {
                    return Err(format!(
                        "bash in {}: another retirement already owns admission",
                        scope.key
                    ));
                };
                let generation = fence.generation();
                self.stopped
                    .lock()
                    .expect("Close stop record poisoned")
                    .push((scope.key.clone(), Some(generation)));
                let outcome = runtime.bash_handles().complete_teardown(&fence).await;
                match fixture_teardown_report(outcome) {
                    Ok(report) => report,
                    Err(()) => {
                        return Err(format!(
                            "bash in {}: fixture teardown fence was superseded",
                            scope.key
                        ));
                    }
                }
            } else {
                let bash = crate::tools::bash::registry::cascade_bash_on_delete(
                    runtime.bash_handles(),
                    &scope.key,
                    &scope.actor,
                    None,
                )
                .await;
                self.stopped
                    .lock()
                    .expect("Close stop record poisoned")
                    .push((scope.key.clone(), bash.teardown_generation));
                bash
            };
            if bash.has_failures() {
                failures.push(format!(
                    "bash in {}: {:?} {:?}",
                    scope.key, bash.kill_failures, bash.scope_uncertainty
                ));
            }
            let legacy_worktree_path = scope.conversation.conv_mode.worktree_path().map(Path::new);
            let legacy_conversation_id = legacy_worktree_path
                .is_none()
                .then_some(scope.conversation.id.as_str());
            let tmux = crate::tools::tmux::registry::cascade_tmux_on_delete(
                runtime.tmux_registry(),
                &scope.key,
                None,
                legacy_worktree_path,
                legacy_conversation_id,
            )
            .await;
            if let Some(error) = tmux.kill_server_error {
                failures.push(format!("tmux in {}: {error}", scope.key));
            }
            crate::terminal::cascade_terminal_on_delete(&runtime.terminals, &scope.key, None).await;
            if let Err(error) = crate::tools::browser::session::cascade_browser_on_delete(
                runtime.browser_sessions(),
                &scope.key,
                &scope.actor,
                None,
            )
            .await
            {
                failures.push(format!("browser in {}: {error}", scope.key));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }

    /// Fixture admission is reopened only for bash generations recorded by this attempt.
    /// Tmux exposes no attempt-owned fence token here, so that fence remains closed.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    async fn reopen_bash_admission_after_fixture_pre_effect(&self) {
        let stopped =
            std::mem::take(&mut *self.stopped.lock().expect("Close stop record poisoned"));
        for (key, generation) in stopped {
            if let Some(generation) = generation {
                self.runtime
                    .bash_handles()
                    .reopen_spawn_admission(&key, generation)
                    .await;
            }
        }
    }

    /// A blocked Close leaves the conversation Open: let it start processes again.
    async fn reopen_after_blocked(&self) {
        let stopped =
            std::mem::take(&mut *self.stopped.lock().expect("Close stop record poisoned"));
        for (key, generation) in stopped {
            if let Some(generation) = generation {
                self.runtime
                    .bash_handles()
                    .reopen_spawn_admission(&key, generation)
                    .await;
            }
            self.runtime.tmux_registry().reopen_after_repair(&key).await;
        }
    }
}

impl OwnedProcesses for HostProcesses {
    fn running(&self) -> Vec<RunningOwnedProcess> {
        self.handle.block_on(self.running_async())
    }

    fn stop_all(&self) -> Result<(), String> {
        self.handle.block_on(self.stop_async())
    }
}

/// Positive evidence only: inspection gaps are logged and never block (REQ-WL-002e).
struct HostWriterProbe;

impl WriterProbe for HostWriterProbe {
    fn positive_writers(&self, path: &Path) -> Vec<WriterEvidence> {
        use super::writer_scan::{CloseWriterObservation, ExternalWriterEvidence};

        let deadline = phoenix_time::Instant::now() + std::time::Duration::from_secs(30);
        match super::writer_scan::quarantine_has_external_writer_until(path, deadline) {
            Ok(ExternalWriterEvidence::Observed(CloseWriterObservation::Authority {
                process,
                matched_path,
                ..
            })) => vec![WriterEvidence {
                pid: process.pid,
                executable: Some(process.executable.display().to_string()),
                matched_path,
            }],
            Ok(ExternalWriterEvidence::Observed(CloseWriterObservation::InspectionGap {
                detector,
                pid,
                reason,
            })) => {
                tracing::debug!(path = %path.display(), ?detector, ?pid, ?reason, "Close writer inspection gap; not a blocker");
                Vec::new()
            }
            Ok(ExternalWriterEvidence::NoPositiveEvidence) => Vec::new(),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "Close writer inspection failed; not a blocker");
                Vec::new()
            }
        }
    }
}

fn publish_archived(broadcasters: Vec<crate::runtime::SseBroadcaster>) {
    for broadcaster in broadcasters {
        let _ = broadcaster.send_seq(|seq| crate::runtime::SseEvent::ConversationUpdate {
            sequence_id: seq,
            update: crate::runtime::ConversationMetadataUpdate {
                slug: None,
                title: None,
                cwd: None,
                project_id: None,
                project_name: None,
                updated_at: None,
                branch_name: None,
                worktree_path: None,
                conv_mode_label: None,
                base_branch: None,
                task_title: None,
                work_scope_key: None,
                model: None,
                archived: Some(true),
                continued_in_conv_id: None,
            },
        });
    }
}

// No effect API exists in production or on platforms without exclusive rename.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "host_fixture_retirement.rs"]
mod fixture_retirement;

#[cfg(test)]
#[path = "host_tests.rs"]
pub(super) mod tests;
