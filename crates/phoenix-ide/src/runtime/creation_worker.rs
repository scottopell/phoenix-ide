use crate::api::handlers::{generate_slug, slugify_label, title_from_text};
use crate::db::{
    ConvMode, ConversationCreationMetadataUpdate, CreationClaimOutcome, ErrorKind, NonEmptyString,
    ProjectManagedRegistrationWitness, ProjectManagedRetirementTarget,
};
use crate::runtime::{ConversationMetadataUpdate, EvictionReason, RuntimeManager, SseEvent};
use crate::state_machine::{ConvState, Event};
use fs2::FileExt;
use phoenix_core::domain::creation_protocol::{
    CreationClaimToken, CreationStatus, CreationWorkerId,
};
use phoenix_llm::ModelRegistry;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
static ISOLATED_CREATION_CLAIMS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static ISOLATED_CREATION_CLAIM_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const PRODUCT_CREATION_OWNER_MARKER: &str = "phoenix-product-creation-owner";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagingOwnershipConflict {
    MissingDurableToken,
    ExistingOccupantNotProvablyOwned,
    OwnerMarkerMissing,
    OwnerMarkerMismatch,
    OwnerMarkerUnreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagingCleanupOutcome {
    Cleaned,
    AlreadyAbsent,
    OwnershipConflict(StagingOwnershipConflict),
}

fn staging_ownership_conflict_diagnostic(conflict: StagingOwnershipConflict) -> &'static str {
    match conflict {
        StagingOwnershipConflict::MissingDurableToken => {
            "product creation staging cleanup ownership conflict: durable ownership token is missing"
        }
        StagingOwnershipConflict::ExistingOccupantNotProvablyOwned => {
            "product creation staging cleanup ownership conflict: existing occupant is not provably owned by this creation"
        }
        StagingOwnershipConflict::OwnerMarkerMissing => {
            "product creation staging cleanup ownership conflict: owner marker is missing"
        }
        StagingOwnershipConflict::OwnerMarkerMismatch => {
            "product creation staging cleanup ownership conflict: owner marker does not match the durable ownership token"
        }
        StagingOwnershipConflict::OwnerMarkerUnreadable => {
            "product creation staging cleanup ownership conflict: owner marker is unreadable"
        }
    }
}

fn staging_cleanup_diagnostic(
    cleanup: &Result<Result<StagingCleanupOutcome, String>, tokio::task::JoinError>,
) -> String {
    match cleanup {
        Ok(Ok(StagingCleanupOutcome::OwnershipConflict(conflict))) => {
            staging_ownership_conflict_diagnostic(*conflict).to_string()
        }
        Ok(Err(error)) => format!("product creation staging cleanup failed: {error}"),
        Err(error) => format!("product creation staging cleanup task failed: {error}"),
        Ok(Ok(StagingCleanupOutcome::Cleaned | StagingCleanupOutcome::AlreadyAbsent)) => {
            "product creation staging cleanup became ambiguous".to_string()
        }
    }
}

async fn checkpoint_product_creation_stage(
    manager: &RuntimeManager,
    claimed: &crate::db::ClaimedProductCreationJob,
    current_stage: &mut crate::db::ProductCreationProvisioningStage,
    stage: crate::db::ProductCreationProvisioningStage,
) -> Result<(), String> {
    let stage = if stage.rank() < current_stage.rank() {
        *current_stage
    } else {
        stage
    };
    if manager
        .db()
        .advance_product_creation_provisioning_stage(&claimed.job.request_id, &claimed.claim, stage)
        .await
        .map_err(|error| error.to_string())?
    {
        *current_stage = stage;
        Ok(())
    } else {
        Err("product creation claim was lost or stage transition was rejected".to_string())
    }
}

#[allow(clippy::too_many_lines)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReadyProjectRoot {
    Managed {
        registration: ProjectManagedRegistrationWitness,
        ordinal: i64,
        path: PathBuf,
        oid: String,
        token: String,
        identity: crate::db::project_root_capture::DirectoryIdentity,
    },
    Shared {
        path: String,
        identity: crate::db::project_root_capture::DirectoryIdentity,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CompleteProjectReadiness {
    roots: Vec<ReadyProjectRoot>,
}

#[derive(Debug, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "Project retirement observation is not wired into Close"
)]
enum ManagedRetirementObservation {
    Present,
    Absent,
}

#[allow(
    dead_code,
    reason = "Project retirement observation is not wired into Close"
)]
fn observe_managed_retirement_target(
    target: &crate::db::ProjectManagedRetirementTarget,
) -> Result<ManagedRetirementObservation, String> {
    if target.registration.is_none() {
        return Err("managed retirement target lacks a durable registration witness".into());
    }
    let path = Path::new(&target.destination);
    match crate::db::project_root_capture::DirectoryIdentity::observe(path) {
        Ok(identity) if identity == target.identity => Ok(ManagedRetirementObservation::Present),
        Ok(_) => Err("managed retirement target physical identity changed".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(path) {
                Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {
                    Ok(ManagedRetirementObservation::Absent)
                }
                Ok(_) => Err("managed retirement target is an unproven occupant".into()),
                Err(other) => Err(format!(
                    "managed retirement target cannot be inspected: {other}"
                )),
            }
        }
        Err(e) => Err(format!("managed retirement target cannot be observed: {e}")),
    }
}

fn observe_project_root_identity(
    root: &crate::db::ProjectRootIntent,
) -> Result<crate::db::project_root_capture::DirectoryIdentity, String> {
    let (path, expected) = match root {
        crate::db::ProjectRootIntent::ManagedGit {
            resolved, identity, ..
        }
        | crate::db::ProjectRootIntent::SharedGit {
            resolved, identity, ..
        }
        | crate::db::ProjectRootIntent::SharedDirectory {
            resolved, identity, ..
        } => (resolved, identity),
    };
    let actual = crate::db::project_root_capture::DirectoryIdentity::observe(Path::new(path))
        .map_err(|e| format!("Project root cannot be observed at {path}: {e}"))?;
    if &actual != expected {
        return Err(format!("Project root identity changed at {path}"));
    }
    Ok(actual)
}

async fn resolve_project_root_pin(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    repository: &str,
    identity: &crate::db::project_root_capture::DirectoryIdentity,
    ordinal: usize,
) -> Result<(String, String), String> {
    let job = &claimed.job;
    let ordinal_i64 = i64::try_from(ordinal).map_err(|error| error.to_string())?;
    if let Some(pin) = manager
        .db()
        .claimed_project_root_pin(&job.request_id, &claimed.claim, ordinal_i64)
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(pin);
    }
    let pin_admission = manager.acquire_local_authority_pass().map_err(|()| {
        "Project root pin resolution rejected after fatal local authority closure".to_string()
    })?;
    let repo = repository.to_owned();
    let identity = identity.clone();
    let pin = run_admitted_blocking(pin_admission, move || {
        let path = Path::new(&repo);
        let _lock = RepositoryMutationLock::acquire(path).map_err(|error| error.0)?;
        if crate::db::project_root_capture::DirectoryIdentity::observe(path)
            .map_err(|error| error.to_string())?
            != identity
        {
            return Err(
                "Project managed source identity changed before pin resolution".to_string(),
            );
        }
        let pin = strict_product_creation_pin_locked(path)?;
        if crate::db::project_root_capture::DirectoryIdentity::observe(path)
            .map_err(|error| error.to_string())?
            != identity
        {
            return Err(
                "Project managed source identity changed during pin resolution".to_string(),
            );
        }
        Ok(pin)
    })
    .await
    .map_err(|error| error.to_string())??;
    if !manager
        .db()
        .observe_project_creation_root_pin(
            &job.request_id,
            u32::try_from(ordinal).map_err(|error| error.to_string())?,
            &claimed.claim,
            &pin.0,
            &pin.1,
        )
        .await
        .map_err(|error| error.to_string())?
    {
        return Err("Project pin or claim changed".into());
    }
    Ok(pin)
}

async fn resolve_project_root_pins(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    workspace: &crate::db::AcceptedProjectWorkspace,
) -> Result<Vec<Option<(String, String)>>, String> {
    let mut pins = Vec::with_capacity(workspace.roots.len());
    for (ordinal, root) in workspace.roots.iter().enumerate() {
        match root {
            crate::db::ProjectRootIntent::ManagedGit {
                resolved: repository,
                identity,
                ..
            } => pins.push(Some(
                resolve_project_root_pin(manager, claimed, repository, identity, ordinal).await?,
            )),
            crate::db::ProjectRootIntent::SharedGit { .. }
            | crate::db::ProjectRootIntent::SharedDirectory { .. } => pins.push(None),
        }
    }
    Ok(pins)
}

#[derive(PartialEq, Eq)]
enum ProjectCheckoutCreation {
    Existing,
    CreatedAndMarked,
}

fn create_project_managed_worktree_if_missing(
    workspace: &crate::db::AcceptedProjectWorkspace,
    root: &crate::db::ProjectRootIntent,
    repository: &str,
    destination: &Path,
    destination_str: &str,
    oid: &str,
    token: &str,
) -> Result<ProjectCheckoutCreation, String> {
    match destination.symlink_metadata() {
        Ok(_) => return Ok(ProjectCheckoutCreation::Existing),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    for captured in &workspace.roots {
        observe_project_root_identity(captured)?;
    }
    ensure_phoenix_staging_ignored(Path::new(repository))?;
    std::fs::create_dir_all(
        destination
            .parent()
            .ok_or("Project destination lacks parent")?,
    )
    .map_err(|e| e.to_string())?;
    observe_project_root_identity(root)?;
    run_git_with_timeout(
        Path::new(repository),
        &["worktree", "add", "--detach", destination_str, oid],
        Duration::from_secs(30),
    )?;
    #[cfg(test)]
    inject_project_root_creation_interruption(destination)?;
    write_project_creation_owner_witness(destination, token)?;
    Ok(ProjectCheckoutCreation::CreatedAndMarked)
}

#[cfg(test)]
type ProjectRootInterruptionHooks =
    std::sync::Mutex<std::collections::HashMap<PathBuf, (u64, tokio::sync::oneshot::Sender<()>)>>;

#[cfg(test)]
static PROJECT_ROOT_CREATION_INTERRUPTION_HOOKS: std::sync::OnceLock<ProjectRootInterruptionHooks> =
    std::sync::OnceLock::new();

#[cfg(test)]
static PROJECT_ROOT_CREATION_INTERRUPTION_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[cfg(test)]
struct ProjectRootCreationInterruptionGuard {
    destination: PathBuf,
    hook_id: u64,
}

#[cfg(test)]
impl Drop for ProjectRootCreationInterruptionGuard {
    fn drop(&mut self) {
        let mut installed = PROJECT_ROOT_CREATION_INTERRUPTION_HOOKS
            .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
            .lock()
            .expect("project-root interruption hook mutex poisoned");
        if installed
            .get(&self.destination)
            .is_some_and(|(id, _)| *id == self.hook_id)
        {
            installed.remove(&self.destination);
        }
    }
}

#[cfg(test)]
fn inject_project_root_creation_interruption(destination: &Path) -> Result<(), String> {
    let sender = PROJECT_ROOT_CREATION_INTERRUPTION_HOOKS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .map_err(|error| error.to_string())?
        .remove(destination);
    if let Some((_, sender)) = sender {
        let _ = sender.send(());
        return Err("injected interruption after git worktree add, before owner witness".into());
    }
    Ok(())
}

#[cfg(test)]
fn install_project_root_creation_interruption(
    destination: &Path,
) -> (
    ProjectRootCreationInterruptionGuard,
    tokio::sync::oneshot::Receiver<()>,
) {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let hook_id =
        PROJECT_ROOT_CREATION_INTERRUPTION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut installed = PROJECT_ROOT_CREATION_INTERRUPTION_HOOKS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .expect("project-root interruption hook mutex poisoned");
    assert!(
        !installed.contains_key(destination),
        "project-root interruption hook already installed"
    );
    installed.insert(destination.to_path_buf(), (hook_id, sender));
    (
        ProjectRootCreationInterruptionGuard {
            destination: destination.to_path_buf(),
            hook_id,
        },
        receiver,
    )
}

#[cfg(test)]
type ProjectRootCreationPauseHooks = std::collections::HashMap<
    (usize, String),
    (
        u64,
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    ),
>;

#[cfg(test)]
static PROJECT_ROOT_CREATED_BEFORE_PRESENCE_HOOK: std::sync::OnceLock<
    std::sync::Mutex<ProjectRootCreationPauseHooks>,
> = std::sync::OnceLock::new();

#[cfg(test)]
static PROJECT_ROOT_CREATION_PAUSE_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[cfg(test)]
struct ProjectRootCreationPauseGuard {
    key: (usize, String),
    hook_id: u64,
}

#[cfg(test)]
impl Drop for ProjectRootCreationPauseGuard {
    fn drop(&mut self) {
        let mut installed = PROJECT_ROOT_CREATED_BEFORE_PRESENCE_HOOK
            .get_or_init(|| std::sync::Mutex::new(ProjectRootCreationPauseHooks::new()))
            .lock()
            .expect("project-root test hook mutex poisoned");
        if installed
            .get(&self.key)
            .is_some_and(|(id, _, _)| *id == self.hook_id)
        {
            installed.remove(&self.key);
        }
    }
}

#[cfg(test)]
async fn pause_after_project_root_creation_before_presence(
    manager: &Arc<RuntimeManager>,
    request_id: &str,
) {
    let key = (Arc::as_ptr(manager) as usize, request_id.to_owned());
    let hook = PROJECT_ROOT_CREATED_BEFORE_PRESENCE_HOOK
        .get_or_init(|| std::sync::Mutex::new(ProjectRootCreationPauseHooks::new()))
        .lock()
        .expect("project-root test hook mutex poisoned")
        .remove(&key);
    if let Some((_, entered, resume)) = hook {
        let _ = entered.send(());
        let _ = resume.await;
    }
}

#[cfg(test)]
fn install_project_root_creation_pause(
    manager: &Arc<RuntimeManager>,
    request_id: &str,
) -> (
    ProjectRootCreationPauseGuard,
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
    let hook_id = PROJECT_ROOT_CREATION_PAUSE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let key = (Arc::as_ptr(manager) as usize, request_id.to_owned());
    let mut installed = PROJECT_ROOT_CREATED_BEFORE_PRESENCE_HOOK
        .get_or_init(|| std::sync::Mutex::new(ProjectRootCreationPauseHooks::new()))
        .lock()
        .expect("project-root test hook mutex poisoned");
    assert!(
        !installed.contains_key(&key),
        "project-root test hook already installed for manager and request"
    );
    installed.insert(key.clone(), (hook_id, entered_tx, resume_rx));
    (
        ProjectRootCreationPauseGuard { key, hook_id },
        entered_rx,
        resume_tx,
    )
}

struct ReadyManagedProjectRootInput<'a> {
    manager: &'a Arc<RuntimeManager>,
    claimed: &'a crate::db::ClaimedProductCreationJob,
    workspace: &'a crate::db::AcceptedProjectWorkspace,
    ordinal: usize,
    root: &'a crate::db::ProjectRootIntent,
    repository: &'a str,
    pin: &'a (String, String),
    planned_checkout_path: &'a str,
}

#[allow(clippy::too_many_lines)]
async fn observe_ready_managed_project_root(
    input: ReadyManagedProjectRootInput<'_>,
) -> Result<ReadyProjectRoot, String> {
    let ReadyManagedProjectRootInput {
        manager,
        claimed,
        workspace,
        ordinal,
        root,
        repository,
        pin,
        planned_checkout_path,
    } = input;
    let ordinal = i64::try_from(ordinal).map_err(|error| error.to_string())?;
    observe_project_root_identity(root)?;
    let destination = PathBuf::from(planned_checkout_path);
    let destination_str = planned_checkout_path;
    let lock = tokio::task::spawn_blocking({
        let repository = repository.to_owned();
        move || RepositoryMutationLock::acquire(Path::new(&repository)).map_err(|e| e.0)
    })
    .await
    .map_err(|e| e.to_string())??;
    observe_project_root_identity(root)?;
    let reservation = manager
        .db()
        .reserve_project_managed_root(crate::db::ReserveProjectManagedRoot {
            request_id: &claimed.job.request_id,
            claim: &claimed.claim,
            ordinal,
            repository,
            destination: destination_str,
            oid: &pin.0,
            expected_token: None,
        })
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Project reservation identity or claim mismatch")?;
    let token = reservation
        .reservation
        .ownership_token
        .as_deref()
        .ok_or("Project reservation token missing")?;
    let durable = manager
        .db()
        .project_managed_presence_retry_target(
            &claimed.job.request_id,
            ordinal,
            claimed.claim.generation,
        )
        .await
        .map_err(|error| error.to_string())?;
    // A previously realized checkout is never recreated, even if its path disappeared.
    let creation = if durable.is_some() || reservation.reservation.status == "present" {
        ProjectCheckoutCreation::Existing
    } else {
        create_project_managed_worktree_if_missing(
            workspace,
            root,
            repository,
            &destination,
            destination_str,
            &pin.0,
            token,
        )?
    };
    #[cfg(test)]
    pause_after_project_root_creation_before_presence(manager, &claimed.job.request_id).await;
    let observation = observe_registered_project_worktree(
        &lock,
        &ProjectWorktreeObservationInput {
            reservation: &reservation.reservation,
            request_id: &claimed.job.request_id,
            ordinal,
            generation: claimed.claim.generation,
        },
        Path::new(repository),
        &destination,
        &pin.0,
    )?;
    if creation == ProjectCheckoutCreation::Existing
        && durable.as_ref() != Some(&observation.target()?)
    {
        return Err(
            "existing Project checkout did not match a durable checkout and registration pair"
                .into(),
        );
    }
    if !manager
        .db()
        .mark_project_managed_root_present(crate::db::MarkProjectManagedRootPresent {
            request_id: &observation.request_id,
            claim: &claimed.claim,
            ordinal: observation.ordinal,
            repository: observation
                .repository
                .to_str()
                .ok_or("repository is not UTF-8")?,
            destination: observation
                .destination
                .to_str()
                .ok_or("destination is not UTF-8")?,
            oid: &observation.oid,
            token: &observation.token,
            identity: &observation.identity,
            registration: &observation.registration,
        })
        .await
        .map_err(|e| e.to_string())?
    {
        return Err("Project observation or claim changed before recording".into());
    }
    Ok(ReadyProjectRoot::Managed {
        ordinal,
        path: observation.destination,
        oid: observation.oid,
        token: observation.token,
        identity: observation.identity,
        registration: observation.registration,
    })
}

async fn observe_ready_managed_project_root_with_lock(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    ordinal: usize,
    repository: &str,
    planned_checkout_path: &str,
    expected_oid: &str,
    lock: &RepositoryMutationLock,
) -> Result<(ReadyProjectRoot, ProjectManagedRetirementTarget), String> {
    let ordinal_i64 = i64::try_from(ordinal).map_err(|error| error.to_string())?;
    let reservation = manager
        .db()
        .claimed_project_managed_reservation(&claimed.job.request_id, &claimed.claim, ordinal_i64)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Project managed-root reservation disappeared before publication")?;
    if reservation.reservation.status != "present"
        || reservation.reservation.repository_identity != repository
        || reservation.reservation.resource_identity != planned_checkout_path
        || reservation.checkout != repository
        || reservation.exact_checkout_oid != expected_oid
    {
        return Err("Project managed-root reservation changed before publication".into());
    }
    let token = reservation
        .reservation
        .ownership_token
        .as_deref()
        .ok_or("Project managed-root reservation token missing before publication")?;
    let observation = observe_registered_project_worktree(
        lock,
        &ProjectWorktreeObservationInput {
            reservation: &reservation.reservation,
            request_id: &claimed.job.request_id,
            ordinal: ordinal_i64,
            generation: claimed.claim.generation,
        },
        Path::new(repository),
        Path::new(planned_checkout_path),
        expected_oid,
    )?;
    if observation.token != token {
        return Err("Project managed-root ownership token changed before publication".into());
    }
    let target = observation.target()?;
    Ok((
        ReadyProjectRoot::Managed {
            ordinal: ordinal_i64,
            path: observation.destination,
            oid: observation.oid,
            token: observation.token,
            identity: observation.identity,
            registration: observation.registration,
        },
        target,
    ))
}

async fn observe_ready_project_root(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    workspace: &crate::db::AcceptedProjectWorkspace,
    ordinal: usize,
    root: &crate::db::ProjectRootIntent,
    pin: Option<&(String, String)>,
    planned_checkout_path: Option<&str>,
) -> Result<ReadyProjectRoot, String> {
    match root {
        crate::db::ProjectRootIntent::ManagedGit { resolved, .. } => {
            let pin = pin.ok_or("Project managed root pin missing")?;
            observe_ready_managed_project_root(ReadyManagedProjectRootInput {
                manager,
                claimed,
                workspace,
                ordinal,
                root,
                repository: resolved,
                pin,
                planned_checkout_path: planned_checkout_path
                    .ok_or("Project managed root lacks a planned checkout")?,
            })
            .await
        }
        crate::db::ProjectRootIntent::SharedGit {
            resolved, identity, ..
        }
        | crate::db::ProjectRootIntent::SharedDirectory {
            resolved, identity, ..
        } => {
            let observed = observe_project_root_identity(root)?;
            if &observed != identity {
                return Err("Project shared root identity changed".into());
            }
            Ok(ReadyProjectRoot::Shared {
                path: resolved.clone(),
                identity: observed,
            })
        }
    }
}

async fn verify_complete_project_readiness(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    workspace: &crate::db::AcceptedProjectWorkspace,
    mut roots: Vec<ReadyProjectRoot>,
) -> Result<CompleteProjectReadiness, String> {
    for (root, ready) in workspace.roots.iter().zip(roots.iter_mut()) {
        match ready {
            ReadyProjectRoot::Shared { identity, .. } => {
                *identity = observe_project_root_identity(root)?;
            }
            ReadyProjectRoot::Managed { .. } => {
                observe_project_root_identity(root)?;
            }
        }
    }
    let current = manager
        .db()
        .claimed_project_workspace(&claimed.job.request_id, &claimed.claim)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Project claim expired before readiness")?;
    if current != *workspace || roots.len() != current.roots.len() {
        return Err("Project capture changed before readiness".into());
    }
    Ok(CompleteProjectReadiness { roots })
}

#[cfg(test)]
fn propose_project_workspace_paths(
    workspace: &crate::db::AcceptedProjectWorkspace,
    product_conversation_id: &str,
    reserved: &[Option<String>],
) -> Result<crate::db::ProposedProjectWorkspacePaths, String> {
    propose_project_workspace_paths_under(workspace, product_conversation_id, reserved, None)
}

fn propose_project_workspace_paths_under(
    workspace: &crate::db::AcceptedProjectWorkspace,
    product_conversation_id: &str,
    reserved: &[Option<String>],
    runtime_home: Option<&Path>,
) -> Result<crate::db::ProposedProjectWorkspacePaths, String> {
    let parsed_id = uuid::Uuid::parse_str(product_conversation_id)
        .map_err(|_| "Project product conversation id is not a UUID".to_string())?;
    if parsed_id.hyphenated().to_string() != product_conversation_id {
        return Err("Project product conversation id is not a canonical UUID".into());
    }
    if workspace.roots.is_empty() || workspace.roots.len() != reserved.len() {
        return Err("Project reservations do not match captured roots".into());
    }
    let composed = workspace.roots.len() > 1;
    let composed_workspace_path = if composed {
        let path = if let Some(runtime_home) = runtime_home {
            runtime_home
                .join("owned-project-workspaces-v2")
                .join(format!("{product_conversation_id}-workspace"))
        } else {
            let source = workspace
                .roots
                .iter()
                .find_map(|root| match root {
                    crate::db::ProjectRootIntent::ManagedGit { resolved, .. } => {
                        Some(Path::new(resolved.as_str()))
                    }
                    crate::db::ProjectRootIntent::SharedGit { .. }
                    | crate::db::ProjectRootIntent::SharedDirectory { .. } => None,
                })
                .or_else(|| match &workspace.roots[0] {
                    crate::db::ProjectRootIntent::ManagedGit { resolved, .. }
                    | crate::db::ProjectRootIntent::SharedGit { resolved, .. }
                    | crate::db::ProjectRootIntent::SharedDirectory { resolved, .. } => {
                        Path::new(resolved).parent()
                    }
                })
                .ok_or("captured Project root has no filesystem parent")?;
            deterministic_worktree_path(
                &source.to_string_lossy(),
                &format!("{product_conversation_id}-workspace"),
            )
        };
        let expected_leaf = format!("{product_conversation_id}-workspace");
        if path.file_name().and_then(|leaf| leaf.to_str()) != Some(expected_leaf.as_str()) {
            return Err("Project workspace destination has an unexpected leaf".into());
        }
        Some(path.to_string_lossy().into_owned())
    } else {
        None
    };
    let roots = workspace
        .roots
        .iter()
        .enumerate()
        .map(|(ordinal, intent)| {
            let managed_checkout_path = match intent {
                crate::db::ProjectRootIntent::ManagedGit { resolved, .. } => {
                    let fresh = deterministic_worktree_path(
                        resolved,
                        &format!("{product_conversation_id}-root-{ordinal}"),
                    );
                    let expected_leaf = format!("{product_conversation_id}-root-{ordinal}");
                    if reserved[ordinal].is_none()
                        && fresh.file_name().and_then(|leaf| leaf.to_str())
                            != Some(expected_leaf.as_str())
                    {
                        return Err("Project checkout destination has an unexpected leaf".into());
                    }
                    Some(
                        reserved[ordinal]
                            .clone()
                            .unwrap_or_else(|| fresh.to_string_lossy().into_owned()),
                    )
                }
                crate::db::ProjectRootIntent::SharedGit { .. }
                | crate::db::ProjectRootIntent::SharedDirectory { .. } => None,
            };
            let ordinal_i64 = i64::try_from(ordinal).map_err(|error| error.to_string())?;
            let exposure_path = composed_workspace_path
                .as_ref()
                .map(|path| {
                    let path = Path::new(path).join(format!("root-{ordinal}"));
                    let expected_leaf = format!("root-{ordinal}");
                    if path.file_name().and_then(|leaf| leaf.to_str())
                        != Some(expected_leaf.as_str())
                    {
                        return Err("Project root exposure has an unexpected leaf".to_owned());
                    }
                    Ok(path.to_string_lossy().into_owned())
                })
                .transpose()?;
            Ok(crate::db::ProposedProjectRootPaths {
                ordinal: ordinal_i64,
                exposure_path,
                managed_checkout_path,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(crate::db::ProposedProjectWorkspacePaths {
        composed_workspace_path,
        roots,
    })
}

async fn observe_complete_project_readiness(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    accepted_workspace: crate::db::AcceptedProjectWorkspace,
) -> Result<CompleteProjectReadiness, String> {
    let current = manager
        .db()
        .claimed_project_workspace(&claimed.job.request_id, &claimed.claim)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Project claim expired before preflight")?;
    if current != accepted_workspace {
        return Err("Project capture changed before preflight".into());
    }
    for root in &accepted_workspace.roots {
        observe_project_root_identity(root)?;
    }
    let plan = manager
        .db()
        .load_or_create_project_workspace_plan(
            &claimed.job.request_id,
            &claimed.claim,
            |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            },
        )
        .await
        .map_err(|error| error.to_string())?;
    let pins = resolve_project_root_pins(manager, claimed, &accepted_workspace).await?;
    if accepted_workspace.roots.len() > 1
        && manager
            .db()
            .claimed_project_composition_authority(&claimed.job.request_id, &claimed.claim)
            .await
            .map_err(|error| error.to_string())?
            .is_none()
    {
        let planned_parent = plan
            .owned_workspace_path
            .as_deref()
            .and_then(|path| Path::new(path).parent());
        if planned_parent
            != Some(
                manager
                    .runtime_home()
                    .join("owned-project-workspaces-v2")
                    .as_path(),
            )
        {
            return Err(
                "legacy Project composition plan has no persisted authority; refusing v2 binding"
                    .into(),
            );
        }
        super::project_composition_parent::verified_ready_binding(
            manager.db(),
            manager.runtime_home(),
        )
        .await?;
    }
    for root in &accepted_workspace.roots {
        observe_project_root_identity(root)?;
    }
    let mut roots = Vec::with_capacity(accepted_workspace.roots.len());
    for (ordinal, (root, pin)) in accepted_workspace.roots.iter().zip(&pins).enumerate() {
        roots.push(
            observe_ready_project_root(
                manager,
                claimed,
                &accepted_workspace,
                ordinal,
                root,
                pin.as_ref(),
                plan.roots[ordinal].managed_checkout_path.as_deref(),
            )
            .await?,
        );
    }
    verify_complete_project_readiness(manager, claimed, &accepted_workspace, roots).await
}

#[cfg(test)]
#[derive(Clone, Default)]
struct CompositionWorkerTestHooks {
    on_lock_contention: Option<Arc<dyn Fn() + Send + Sync>>,
    after_absent_authority_lookup: Option<Arc<dyn Fn() + Send + Sync>>,
    after_authority_commit: Option<Arc<dyn Fn() + Send + Sync>>,
    before_authorization: Option<Arc<dyn Fn() + Send + Sync>>,
    after_authorization: Option<Arc<dyn Fn() + Send + Sync>>,
    after_install: Option<Arc<dyn Fn() + Send + Sync>>,
}

async fn realize_owned_project_composition(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    workspace: &crate::db::AcceptedProjectWorkspace,
    readiness: &CompleteProjectReadiness,
) -> Result<(), String> {
    realize_owned_project_composition_inner(
        manager,
        claimed,
        workspace,
        readiness,
        #[cfg(test)]
        None,
    )
    .await
}

#[cfg(test)]
async fn realize_owned_project_composition_with_test_hooks(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    workspace: &crate::db::AcceptedProjectWorkspace,
    readiness: &CompleteProjectReadiness,
    hooks: CompositionWorkerTestHooks,
) -> Result<(), String> {
    realize_owned_project_composition_inner(manager, claimed, workspace, readiness, Some(hooks))
        .await
}

fn project_composition_link_entries(
    plan: &crate::db::ProjectWorkspacePlan,
    readiness: &CompleteProjectReadiness,
) -> Result<Vec<(String, String)>, String> {
    if plan.roots.len() != readiness.roots.len() {
        return Err("Project composition plan does not match ready root witnesses".into());
    }
    let workspace = plan
        .owned_workspace_path
        .as_deref()
        .ok_or("Project composition plan has no owned workspace")?;
    plan.roots
        .iter()
        .zip(&readiness.roots)
        .map(|(planned, ready)| {
            let exposure = Path::new(&planned.exposure_path);
            let entry = exposure
                .strip_prefix(workspace)
                .map_err(|_| "Project exposure is outside its owned workspace")?;
            let mut components = entry.components();
            let Some(std::path::Component::Normal(name)) = components.next() else {
                return Err("Project exposure has no safe direct-child entry".into());
            };
            if components.next().is_some() {
                return Err("Project exposure is not a direct workspace child".into());
            }
            let entry = name
                .to_str()
                .ok_or("Project exposure entry is not valid UTF-8")?
                .to_owned();
            let target = planned
                .managed_checkout_path
                .as_deref()
                .unwrap_or_else(|| match &planned.intent {
                    crate::db::ProjectRootIntent::ManagedGit { resolved, .. }
                    | crate::db::ProjectRootIntent::SharedGit { resolved, .. }
                    | crate::db::ProjectRootIntent::SharedDirectory { resolved, .. } => resolved,
                });
            verify_project_composition_target_witness(planned, ready, target)?;
            Ok((entry, target.to_owned()))
        })
        .collect()
}

fn verify_project_composition_target_witness(
    planned: &crate::db::PlannedProjectRoot,
    ready: &ReadyProjectRoot,
    target: &str,
) -> Result<(), String> {
    let path = Path::new(target);
    match ready {
        ReadyProjectRoot::Managed {
            ordinal,
            path: ready_path,
            oid,
            token,
            identity,
            registration,
        } => {
            if planned.managed_checkout_path.as_deref() != Some(target)
                || ready_path != path
                || *ordinal != planned.ordinal
            {
                return Err(
                    "managed Project composition target differs from its ready witness".into(),
                );
            }
            if crate::db::project_root_capture::DirectoryIdentity::observe(path).map_err(
                |error| format!("managed Project composition target is unavailable: {error}"),
            )? != *identity
            {
                return Err("managed Project composition target identity changed".into());
            }
            verify_existing_product_creation_staging(path, oid, Some(token))?;
            let crate::db::ProjectRootIntent::ManagedGit { resolved, .. } = &planned.intent else {
                return Err("managed Project composition target has no managed repository".into());
            };
            let common =
                std::fs::canonicalize(git_common_dir_for_repository_root(Path::new(resolved))?)
                    .map_err(|error| error.to_string())?;
            if observe_project_managed_registration(&common, path)? != *registration {
                return Err("managed Project composition target registration changed".into());
            }
        }
        ReadyProjectRoot::Shared {
            path: ready_path,
            identity,
        } => {
            if ready_path != target {
                return Err(
                    "shared Project composition target differs from its ready witness".into(),
                );
            }
            if crate::db::project_root_capture::DirectoryIdentity::observe(path).map_err(
                |error| format!("shared Project composition target is unavailable: {error}"),
            )? != *identity
            {
                return Err("shared Project composition target identity changed".into());
            }
        }
    }
    Ok(())
}

#[allow(
    clippy::too_many_lines,
    reason = "keeps claim authorization and filesystem lock lifecycle together"
)]
async fn realize_owned_project_composition_inner(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    workspace: &crate::db::AcceptedProjectWorkspace,
    readiness: &CompleteProjectReadiness,
    #[cfg(test)] hooks: Option<CompositionWorkerTestHooks>,
) -> Result<(), String> {
    let plan = manager
        .db()
        .load_or_create_project_workspace_plan(&claimed.job.request_id, &claimed.claim, |_, _| {
            Err(crate::db::DbError::ProductCreationIntentInvalid(
                "Project workspace plan disappeared before composition".into(),
            ))
        })
        .await
        .map_err(|error| error.to_string())?;
    if readiness.roots.len() != workspace.roots.len() {
        return Err("Project composition readiness does not match its accepted roots".into());
    }
    if workspace.roots.len() == 1 {
        return Ok(());
    }
    if workspace.roots.is_empty() {
        return Err("Project composition requires at least one accepted root".into());
    }
    let Some(destination) = plan.owned_workspace_path.as_deref() else {
        return Ok(());
    };

    let runtime_home = manager.runtime_home().to_path_buf();
    let expected_parent = manager.runtime_home().join("owned-project-workspaces-v2");
    let parent = Path::new(destination)
        .parent()
        .ok_or("Project composition destination has no parent")?
        .to_path_buf();
    if !super::project_composition_parent::is_allowed_parent(manager.runtime_home(), &parent, true)
    {
        return Err("Project composition plan is outside the Phoenix runtime home".into());
    }
    let persisted_authority = manager
        .db()
        .claimed_project_composition_authority(&claimed.job.request_id, &claimed.claim)
        .await
        .map_err(|error| error.to_string())?;
    #[cfg(test)]
    let authority_was_absent = persisted_authority.is_none();
    #[cfg(test)]
    if authority_was_absent {
        if let Some(hook) = hooks
            .as_ref()
            .and_then(|hooks| hooks.after_absent_authority_lookup.clone())
        {
            tokio::task::spawn_blocking(move || hook())
                .await
                .map_err(|error| format!("absent-authority test hook failed: {error}"))?;
        }
    }

    if persisted_authority.is_none() && parent != expected_parent {
        return Err(
            "legacy Project composition plan has no persisted authority; refusing v2 binding"
                .into(),
        );
    }
    if let Some(authority) = &persisted_authority {
        if authority.workspace_path != destination
            || authority.product_conversation_id != claimed.job.product_conversation_id
        {
            return Err("persisted Project composition authority does not match the plan".into());
        }
    }
    let parent_admission = manager.acquire_local_authority_pass().map_err(|()| {
        "Project composition parent setup rejected after fatal local authority closure".to_string()
    })?;
    let manager_for_setup = manager.clone();
    let persisted_authority_for_setup = persisted_authority.clone();
    let (parent, parent_identity) = run_admitted_blocking(parent_admission, move || {
        if let Some(authority) = persisted_authority_for_setup {
            let identity = super::project_workspace_composition::parent_identity(&parent)?;
            if identity != authority.parent_identity {
                return Err("owned composition parent physical identity changed".into());
            }
            Ok::<_, String>((parent, identity))
        } else {
            let ready = tokio::runtime::Handle::current().block_on(
                super::project_composition_parent::verified_ready_binding(
                    manager_for_setup.db(),
                    &runtime_home,
                ),
            )?;
            Ok((ready.path, ready.identity))
        }
    })
    .await
    .map_err(|error| format!("composition parent setup join failed: {error}"))??;

    let authority = if let Some(authority) = persisted_authority {
        authority
    } else {
        let token = uuid::Uuid::new_v4().to_string();
        manager
            .db()
            .establish_project_composition_authority(
                &claimed.job.request_id,
                &claimed.job.product_conversation_id,
                &claimed.claim,
                &plan,
                &token,
                &parent_identity,
            )
            .await
            .map_err(|error| error.to_string())?
    };
    #[cfg(test)]
    if authority_was_absent {
        if let Some(hook) = hooks
            .as_ref()
            .and_then(|hooks| hooks.after_authority_commit.clone())
        {
            tokio::task::spawn_blocking(move || hook())
                .await
                .map_err(|error| format!("authority-commit test hook failed: {error}"))?;
        }
    }
    if authority.workspace_path != destination
        || authority.parent_identity != parent_identity
        || authority.product_conversation_id != claimed.job.product_conversation_id
    {
        return Err(
            "persisted Project composition authority does not match the plan or parent".into(),
        );
    }
    let durable_authority = manager
        .db()
        .claimed_project_composition_authority(&claimed.job.request_id, &claimed.claim)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Project composition authority disappeared before lock acquisition")?;
    if durable_authority != authority {
        return Err("Project composition authority changed before lock acquisition".into());
    }

    let lock_parent = parent.clone();
    let lock_authority = authority.clone();
    #[cfg(test)]
    let on_lock_contention = hooks
        .as_ref()
        .and_then(|hooks| hooks.on_lock_contention.clone());
    let lock_admission = manager.acquire_local_authority_pass().map_err(|()| {
        "Project composition lock acquisition rejected after fatal local authority closure"
            .to_string()
    })?;
    let lock = run_admitted_blocking(lock_admission, move || {
        #[cfg(test)]
        if let Some(on_lock_contention) = on_lock_contention {
            return super::project_workspace_composition::acquire_workspace_effect_lock_with_contention_hook(
                &lock_authority,
                &lock_parent,
                move || on_lock_contention(),
            )
            .map_err(|error| error.to_string());
        }
        super::project_workspace_composition::acquire_workspace_effect_lock(
            &lock_authority,
            &lock_parent,
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("composition lock join failed: {error}"))??;

    let current = manager
        .db()
        .claimed_project_workspace(&claimed.job.request_id, &claimed.claim)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Project claim expired while waiting for composition lock")?;
    if current != *workspace {
        return Err("Project capture changed while waiting for composition lock".into());
    }
    let durable_authority = manager
        .db()
        .claimed_project_composition_authority(&claimed.job.request_id, &claimed.claim)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Project composition authority disappeared while waiting for lock")?;
    if durable_authority != authority {
        return Err("Project composition authority changed while waiting for lock".into());
    }

    let live_before_stage = manager
        .db()
        .claimed_project_workspace(&claimed.job.request_id, &claimed.claim)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Project claim expired immediately before composition stage creation")?;
    if live_before_stage != *workspace {
        return Err("Project capture changed immediately before composition stage creation".into());
    }
    let persisted_stage_identity = manager
        .db()
        .project_composition_stage_identity(&claimed.job.request_id, &claimed.claim, &authority)
        .await
        .map_err(|error| error.to_string())?;
    let (persisted_stage_identity, lock) = if let Some(identity) = persisted_stage_identity {
        (identity, lock)
    } else {
        let parent_for_stage = parent.clone();
        let authority_for_stage = authority.clone();
        let stage_admission = manager.acquire_local_authority_pass().map_err(|()| {
            "Project composition stage preparation rejected after fatal local authority closure"
                .to_string()
        })?;
        let (stage_identity, lock) = run_admitted_blocking(stage_admission, move || {
            let stage_identity = super::project_workspace_composition::prepare_stage(
                &authority_for_stage,
                &parent_for_stage,
            )?;
            Ok::<_, String>((stage_identity, lock))
        })
        .await
        .map_err(|error| format!("composition stage preparation join failed: {error}"))??;
        let persisted = manager
            .db()
            .claim_project_composition_stage(
                &claimed.job.request_id,
                &claimed.claim,
                &authority,
                &stage_identity,
            )
            .await
            .map_err(|error| error.to_string())?;
        (persisted, lock)
    };
    let initial_receipts = manager
        .db()
        .project_composition_link_receipts(
            &claimed.job.request_id,
            &claimed.claim,
            &authority,
            &persisted_stage_identity,
        )
        .await
        .map_err(|error| error.to_string())?
        .receipts()
        .to_vec();
    let entries = project_composition_link_entries(&plan, readiness)?;
    let link_authority = authority.clone();
    let link_parent = parent.clone();
    let link_stage_identity = persisted_stage_identity.clone();
    let link_manager = manager.clone();
    let link_request_id = claimed.job.request_id.clone();
    let link_claim = claimed.claim.clone();
    let link_readiness = readiness.clone();
    let link_plan = plan.clone();
    let link_admission = manager.acquire_local_authority_pass().map_err(|()| {
        "Project composition link creation rejected after fatal local authority closure".to_string()
    })?;
    let (receipts, lock) = run_admitted_blocking(link_admission, move || {
        let expected_receipts = std::cell::RefCell::new(initial_receipts.clone());
        let receipts = super::project_workspace_composition::create_project_composition_links(
            &link_authority,
            &lock,
            &link_parent,
            &link_stage_identity,
            &entries,
            &initial_receipts,
            |ordinal| {
                let expected = expected_receipts.borrow();
                let (planned, ready) = link_plan
                    .roots
                    .get(ordinal)
                    .zip(link_readiness.roots.get(ordinal))
                    .ok_or("Project composition link ordinal has no ready target witness")?;
                let target = planned.managed_checkout_path.as_deref().unwrap_or_else(|| {
                    match &planned.intent {
                        crate::db::ProjectRootIntent::ManagedGit { resolved, .. }
                        | crate::db::ProjectRootIntent::SharedGit { resolved, .. }
                        | crate::db::ProjectRootIntent::SharedDirectory { resolved, .. } => {
                            resolved
                        }
                    }
                });
                verify_project_composition_target_witness(planned, ready, target)?;
                tokio::runtime::Handle::current()
                    .block_on(link_manager.db().admit_project_composition_link_creation(
                        &link_request_id,
                        &link_claim,
                        &link_authority,
                        &link_stage_identity,
                        expected.as_slice(),
                        ordinal,
                        &entries[ordinal].0,
                        &entries[ordinal].1,
                    ))
                    .map_err(|error| error.to_string())
            },
            |permit, receipt| {
                tokio::runtime::Handle::current()
                    .block_on(link_manager.db().record_project_composition_link_receipt(
                        &link_request_id,
                        &link_authority,
                        &link_stage_identity,
                        permit,
                        receipt,
                    ))
                    .map_err(|error| error.to_string())?;
                expected_receipts.borrow_mut().push(receipt.clone());
                Ok(())
            },
        )?;
        Ok::<_, String>((receipts, lock))
    })
    .await
    .map_err(|error| format!("composition link creation join failed: {error}"))??;

    let parent_for_install = parent.clone();
    let manager_for_recheck = manager.clone();
    let request_id = claimed.job.request_id.clone();
    let claim = claimed.claim.clone();
    #[cfg(test)]
    let after_authorization = hooks
        .as_ref()
        .and_then(|hooks| hooks.after_authorization.clone());
    #[cfg(test)]
    let after_install = hooks.as_ref().and_then(|hooks| hooks.after_install.clone());
    let install_plan = plan.clone();
    let install_readiness = readiness.clone();
    let install_admission = manager.acquire_local_authority_pass().map_err(|()| {
        "Project composition installation rejected after fatal local authority closure".to_string()
    })?;
    let install_result = run_admitted_blocking(install_admission, move || {
        let result = super::project_workspace_composition::install_with_receipts(
            &authority,
            &parent_for_install,
            &persisted_stage_identity,
            &receipts,
            || {
                #[cfg(test)]
                if let Some(before_authorization) = hooks
                    .as_ref()
                    .and_then(|hooks| hooks.before_authorization.as_ref())
                {
                    before_authorization();
                }
                tokio::runtime::Handle::current()
                    .block_on(
                        manager_for_recheck
                            .db()
                            .authorize_project_composition_install(
                                &request_id,
                                &claim,
                                &authority,
                                &persisted_stage_identity,
                            ),
                    )
                    .map_err(|error| error.to_string())?;
                #[cfg(test)]
                if let Some(after_authorization) = &after_authorization {
                    after_authorization();
                }
                Ok(())
            },
            || {
                super::project_workspace_composition::validate_project_composition_link_inventory(
                    &authority,
                    &parent_for_install,
                    &persisted_stage_identity,
                    &receipts,
                )?;
                for (planned, ready) in install_plan.roots.iter().zip(&install_readiness.roots) {
                    let target =
                        planned
                            .managed_checkout_path
                            .as_deref()
                            .unwrap_or_else(|| match &planned.intent {
                                crate::db::ProjectRootIntent::ManagedGit { resolved, .. }
                                | crate::db::ProjectRootIntent::SharedGit { resolved, .. }
                                | crate::db::ProjectRootIntent::SharedDirectory {
                                    resolved, ..
                                } => resolved,
                            });
                    verify_project_composition_target_witness(planned, ready, target)?;
                }
                Ok(())
            },
        );
        #[cfg(test)]
        if let (Ok(()), Some(after_install)) = (&result, &after_install) {
            after_install();
        }
        drop(lock);
        result
    })
    .await
    .map_err(|error| format!("composition install join failed: {error}"))?;
    install_result?;
    let current = manager
        .db()
        .claimed_project_workspace(&claimed.job.request_id, &claimed.claim)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Project claim expired after composition installation")?;
    if current != *workspace {
        return Err("Project capture changed after composition installation".into());
    }
    Ok(())
}

struct ProductCreationTarget {
    cwd: String,
    conv_mode: ConvMode,
    authority_kind: phoenix_core::work_scope::AuthorityKind,
    environment: phoenix_core::work_scope::EnvironmentContext,
    logical_base: Option<String>,
    staging_repo: Option<String>,
    staging_oid: Option<String>,
}

async fn resolve_managed_product_creation_pin(
    manager: &RuntimeManager,
    claimed: &crate::db::ClaimedProductCreationJob,
    repository: &str,
    current_stage: &mut crate::db::ProductCreationProvisioningStage,
) -> Result<(String, String), String> {
    use crate::db::ProductCreationProvisioningStage as Stage;
    checkpoint_product_creation_stage(manager, claimed, current_stage, Stage::ResolveStartingPin)
        .await?;
    let job = &claimed.job;
    if let (Some(oid), Some(base)) = (
        job.pin_exact_checkout_oid.clone(),
        job.pin_logical_base.clone(),
    ) {
        return Ok((oid, base));
    }
    let repository = repository.to_owned();
    let resolved =
        tokio::task::spawn_blocking(move || strict_product_creation_pin(Path::new(&repository)))
            .await
            .map_err(|error| format!("starting-pin join failed: {error}"))??;
    match manager
        .db()
        .pin_product_creation_once(
            &job.request_id,
            &claimed.claim,
            &resolved.0,
            &resolved.1,
            "fresh",
        )
        .await
        .map_err(|error| error.to_string())?
    {
        crate::db::ProductCreationPinOutcome::Pinned(_)
        | crate::db::ProductCreationPinOutcome::Same(_) => Ok(resolved),
        crate::db::ProductCreationPinOutcome::Conflict(existing) => Ok((
            existing
                .pin_exact_checkout_oid
                .ok_or_else(|| "conflicting pin lacked OID".to_string())?,
            existing
                .pin_logical_base
                .ok_or_else(|| "conflicting pin lacked logical base".to_string())?,
        )),
    }
}

async fn reserve_managed_product_creation_worktree(
    manager: &RuntimeManager,
    claimed: &crate::db::ClaimedProductCreationJob,
    repository: &str,
    oid: &str,
) -> Result<(PathBuf, crate::db::ProductCreationResourceReservation), String> {
    let job = &claimed.job;
    let planned_path =
        deterministic_worktree_path(repository, job.product_conversation_id.as_str());
    let reservation_id = format!("{}:worktree", job.request_id);
    let reserved = manager
        .db()
        .reserve_product_creation_resource(
            &reservation_id,
            &job.request_id,
            &claimed.claim,
            repository,
            planned_path.to_string_lossy().as_ref(),
            phoenix_time::utc_now(),
        )
        .await
        .map_err(|error| error.to_string())?;
    if !reserved {
        return Err("product creation claim was lost before reserving worktree".to_string());
    }
    let reservation = manager
        .db()
        .get_product_creation_resource_reservations(&job.request_id)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|reservation| reservation.id == reservation_id)
        .ok_or_else(|| "product creation worktree reservation disappeared".to_string())?;
    if !manager
        .db()
        .record_product_creation_staging(
            &job.request_id,
            &claimed.claim,
            planned_path.to_string_lossy().as_ref(),
            repository,
            oid,
        )
        .await
        .map_err(|error| error.to_string())?
    {
        return Err("product creation staging claim was lost".to_string());
    }
    Ok((planned_path, reservation))
}

async fn materialize_managed_product_creation_worktree(
    manager: &RuntimeManager,
    claimed: &crate::db::ClaimedProductCreationJob,
    repository: &str,
    oid: &str,
    current_stage: &mut crate::db::ProductCreationProvisioningStage,
) -> Result<String, String> {
    use crate::db::ProductCreationProvisioningStage as Stage;
    checkpoint_product_creation_stage(manager, claimed, current_stage, Stage::MaterializeWorktree)
        .await?;
    let job = &claimed.job;
    let (planned_path, reservation) =
        reserve_managed_product_creation_worktree(manager, claimed, repository, oid).await?;
    let lock_admission = manager.acquire_local_authority_pass().map_err(|()| {
        "Product worktree lock acquisition rejected after fatal local authority closure".to_string()
    })?;
    let materialization_lock = run_admitted_blocking(lock_admission, {
        let repository = repository.to_owned();
        move || RepositoryMutationLock::acquire(Path::new(&repository)).map_err(|error| error.0)
    })
    .await
    .map_err(|error| format!("repository lock acquisition join failed: {error}"))??;
    let persisted_token = reservation.ownership_token.clone();
    let ownership_token = persisted_token
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if !manager
        .db()
        .record_product_creation_resource_ownership(
            &job.request_id,
            &claimed.claim,
            &planned_path.to_string_lossy(),
            &ownership_token,
            phoenix_time::utc_now(),
        )
        .await
        .map_err(|error| error.to_string())?
    {
        return Err("product creation claim was lost before materializing worktree".to_string());
    }
    let materialization_admission = manager.acquire_local_authority_pass().map_err(|()| {
        "Product worktree materialization rejected after fatal local authority closure".to_string()
    })?;
    let persisted_token = Some(ownership_token.clone());
    let (worktree, ownership_token) = run_admitted_blocking(materialization_admission, {
        let repository = repository.to_owned();
        let oid = oid.to_owned();
        let key = job.product_conversation_id.to_string();
        move || {
            let _lock = materialization_lock;
            ensure_phoenix_staging_ignored(Path::new(&repository))?;
            let path = deterministic_worktree_path(&repository, &key);
            let already_present = path.try_exists().map_err(|error| {
                format!("could not inspect staging path {}: {error}", path.display())
            })?;
            let token = if already_present {
                verify_existing_product_creation_staging(&path, &oid, persisted_token.as_deref())?
            } else {
                std::fs::create_dir_all(
                    path.parent()
                        .ok_or_else(|| "worktree path lacked parent".to_string())?,
                )
                .map_err(|error| error.to_string())?;
                run_git_with_timeout(
                    Path::new(&repository),
                    &[
                        "worktree",
                        "add",
                        "--detach",
                        path.to_string_lossy().as_ref(),
                        &oid,
                    ],
                    Duration::from_secs(30),
                )?;
                write_product_creation_owner_marker(&path, &ownership_token)?;
                ownership_token
            };
            Ok::<(String, String), String>((path.to_string_lossy().to_string(), token))
        }
    })
    .await
    .map_err(|error| format!("worktree materialization join failed: {error}"))??;
    NonEmptyString::new(worktree.clone())
        .map_err(|_| "materialized worktree path was empty".to_string())?;
    if reservation.status == "reserved"
        && !manager
            .db()
            .mark_product_creation_resource_present(
                &job.request_id,
                &claimed.claim,
                &planned_path.to_string_lossy(),
                &ownership_token,
                phoenix_time::utc_now(),
            )
            .await
            .map_err(|error| error.to_string())?
    {
        return Err("product creation claim was lost after materializing worktree".to_string());
    }
    Ok(worktree)
}

async fn resolve_product_creation_target(
    manager: &RuntimeManager,
    claimed: &crate::db::ClaimedProductCreationJob,
    cwd: String,
    repo_root: Option<String>,
    shared_checkout: bool,
    current_stage: &mut crate::db::ProductCreationProvisioningStage,
) -> Result<ProductCreationTarget, String> {
    use crate::db::ProductCreationProvisioningStage as Stage;
    if let Some(repository) = repo_root.filter(|_| !shared_checkout) {
        let repository = repository.trim().to_string();
        let (oid, logical_base) =
            resolve_managed_product_creation_pin(manager, claimed, &repository, current_stage)
                .await?;
        let worktree = materialize_managed_product_creation_worktree(
            manager,
            claimed,
            &repository,
            &oid,
            current_stage,
        )
        .await?;
        let path = NonEmptyString::new(worktree.clone())
            .map_err(|_| "materialized worktree path was empty".to_string())?;
        let base = NonEmptyString::new(logical_base.clone())
            .map_err(|_| "logical base was empty".to_string())?;
        return Ok(ProductCreationTarget {
            cwd: worktree.clone(),
            conv_mode: ConvMode::DetachedProductCreation {
                worktree_path: path,
                base_branch: base,
            },
            authority_kind: phoenix_core::work_scope::AuthorityKind::RestrictedExplore,
            environment: phoenix_core::work_scope::EnvironmentContext::AllocatedWorktree {
                cwd: worktree.clone(),
                worktree_path: worktree,
                branch_name: None,
                base_branch: Some(logical_base.clone()),
            },
            logical_base: Some(logical_base),
            staging_repo: Some(repository),
            staging_oid: Some(oid),
        });
    }
    checkpoint_product_creation_stage(manager, claimed, current_stage, Stage::ResolveStartingPin)
        .await?;
    checkpoint_product_creation_stage(manager, claimed, current_stage, Stage::MaterializeWorktree)
        .await?;
    let authority_kind = phoenix_core::work_scope::AuthorityKind::Direct;
    let environment = phoenix_core::work_scope::EnvironmentContext::UnownedCwd { cwd: cwd.clone() };
    Ok(ProductCreationTarget {
        cwd,
        conv_mode: ConvMode::Direct,
        authority_kind,
        environment,
        logical_base: None,
        staging_repo: None,
        staging_oid: None,
    })
}

async fn publish_product_creation(
    manager: &RuntimeManager,
    claimed: &crate::db::ClaimedProductCreationJob,
    current_stage: &mut crate::db::ProductCreationProvisioningStage,
    input: crate::db::ProductCreationPublishInput,
) -> Result<(), String> {
    checkpoint_product_creation_stage(
        manager,
        claimed,
        current_stage,
        crate::db::ProductCreationProvisioningStage::CommitMetadata,
    )
    .await?;
    if !manager
        .db()
        .publish_product_creation_atomically(&input)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err("product creation publication claim was lost".to_string());
    }
    Ok(())
}

async fn deliver_published_product_creation(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<(), String> {
    let delivery = manager
        .db()
        .get_product_creation_job(&claimed.job.request_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "published product creation job disappeared".to_string())?;
    let delivery_claim = crate::db::ClaimedProductCreationJob {
        claim: claimed.claim.clone(),
        job: delivery,
    };
    Box::pin(deliver_product_creation_objective_inner(
        manager,
        &delivery_claim,
    ))
    .await
}

async fn resolve_product_creation_context(
    manager: &RuntimeManager,
    claimed: &crate::db::ClaimedProductCreationJob,
    current_stage: &mut crate::db::ProductCreationProvisioningStage,
) -> Result<(String, Option<String>, bool), String> {
    use crate::db::ProductCreationProvisioningStage as Stage;
    let job = &claimed.job;
    checkpoint_product_creation_stage(manager, claimed, current_stage, Stage::ValidateIntent)
        .await?;
    let shared_checkout =
        job.intent.workspace == crate::db::ProductCreationWorkspace::UseThisCheckout;
    let cwd_admission = manager.acquire_local_authority_pass().map_err(|()| {
        "Product creation directory setup rejected after fatal local authority closure".to_string()
    })?;
    let cwd = run_admitted_blocking(cwd_admission, {
        let cwd = job.intent.cwd.clone();
        let home = manager.runtime_home().to_path_buf();
        move || {
            if shared_checkout && !Path::new(&cwd).is_dir() {
                return Err(format!(
                    "Use this checkout needs an existing directory, but {cwd} is not one"
                ));
            }
            crate::conversation_cwd::ensure_product_creation_cwd(&cwd, &home)
                .map(crate::conversation_cwd::ValidConversationCwd::into_raw)
                .map_err(|error| error.to_string())
        }
    })
    .await
    .map_err(|error| format!("directory creation join failed: {error}"))??;
    checkpoint_product_creation_stage(manager, claimed, current_stage, Stage::ResolveRepository)
        .await?;
    let direct_gateway = matches!(
        job.intent.origin,
        crate::db::ProductCreationOrigin::SlackGateway { .. }
    );
    let repo_root = if direct_gateway {
        None
    } else {
        tokio::task::spawn_blocking({
            let cwd = cwd.clone();
            move || discover_product_repository(Path::new(&cwd))
        })
        .await
        .map_err(|error| format!("repository discovery join failed: {error}"))??
    };
    if shared_checkout && repo_root.is_none() {
        return Err(format!(
            "Use this checkout requires a Git checkout, but {cwd} is not inside one"
        ));
    }
    Ok((cwd, repo_root, shared_checkout))
}

fn build_product_creation_conversation(
    job: &crate::db::ProductCreationJobRecord,
    target: &ProductCreationTarget,
    conversation_id: String,
    scope_id: phoenix_core::work_scope::WorkScopeId,
    now: chrono::DateTime<chrono::Utc>,
) -> crate::db::Conversation {
    crate::db::Conversation {
        id: conversation_id,
        product_conversation_id: job.product_conversation_id.clone(),
        slug: Some(generate_slug()),
        title: (!job.intent.objective.trim().is_empty())
            .then(|| title_from_text(&job.intent.objective)),
        cwd: target.cwd.clone(),
        parent_conversation_id: None,
        user_initiated: true,
        state: ConvState::Idle,
        state_updated_at: now,
        created_at: now,
        updated_at: now,
        archived: true,
        model: job.intent.model.clone(),
        effort: job.intent.effort,
        service_tier: phoenix_core::domain::llm_types::ServiceTier::Standard,
        project_id: None,
        conv_mode: target.conv_mode.clone(),
        runtime_role: phoenix_core::work_scope::RuntimeRole::User,
        attached_work_scope_id: Some(scope_id),
        desired_base_branch: target.logical_base.clone(),
        message_count: 0,
        transcript_generation: 1,
        seed_parent_id: None,
        seed_label: None,
        continued_in_conv_id: None,
        llm_language: job.intent.llm_language,
        spawned_from_conversation_id: None,
    }
}

trait ProjectCreationPublicationHandler {
    fn admit(&self, _accepted: &crate::db::AcceptedProjectWorkspace) -> Result<(), String> {
        Ok(())
    }
    fn publish<'a>(
        &'a self,
        manager: &'a Arc<RuntimeManager>,
        claimed: &'a crate::db::ClaimedProductCreationJob,
        workspace: &'a crate::db::AcceptedProjectWorkspace,
        readiness: &'a CompleteProjectReadiness,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>;
}

enum ProjectPublicationAuthority {
    Disabled,
    #[cfg(test)]
    Isolated,
}

fn admit_isolated_mixed_project(
    accepted: &crate::db::AcceptedProjectWorkspace,
) -> Result<(), String> {
    use crate::db::ProjectRootIntent::{ManagedGit, SharedDirectory};
    if accepted.roots.len() == 2
        && accepted
            .roots
            .iter()
            .filter(|r| matches!(r, ManagedGit { .. }))
            .count()
            == 1
        && accepted
            .roots
            .iter()
            .filter(|r| matches!(r, SharedDirectory { .. }))
            .count()
            == 1
    {
        Ok(())
    } else {
        Err("isolated publication requires one managed Git root and one shared directory".into())
    }
}

#[allow(clippy::too_many_lines)]
async fn publish_claimed_mixed_project(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    accepted: &crate::db::AcceptedProjectWorkspace,
    initial_readiness: &CompleteProjectReadiness,
    publication_authority: ProjectPublicationAuthority,
    #[cfg(test)] sentinel: Option<&Path>,
) -> Result<(), String> {
    if matches!(publication_authority, ProjectPublicationAuthority::Disabled) {
        return Err("Project workspace realization is not ready; publication is blocked".into());
    }

    admit_isolated_mixed_project(accepted)?;
    let db = manager.db();
    let request_id = &claimed.job.request_id;
    let plan = db
        .load_or_create_project_workspace_plan(request_id, &claimed.claim, |_, _| {
            Err(crate::db::DbError::ProductCreationIntentInvalid(
                "publication handler requires the worker's persisted plan".into(),
            ))
        })
        .await
        .map_err(|error| error.to_string())?;
    let authority = db
        .claimed_project_composition_authority(request_id, &claimed.claim)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "installed composition has no durable authority".to_string())?;
    let stage_identity = db
        .project_composition_stage_identity(request_id, &claimed.claim, &authority)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "installed composition has no persisted stage identity".to_string())?;
    let parent = Path::new(&authority.workspace_path)
        .parent()
        .ok_or_else(|| "owned composition workspace has no parent".to_string())?
        .to_path_buf();
    let (managed_ordinal, managed_root) = accepted
        .roots
        .iter()
        .enumerate()
        .find_map(|(ordinal, root)| match root {
            crate::db::ProjectRootIntent::ManagedGit { resolved, .. } => {
                Some((ordinal, resolved.clone()))
            }
            _ => None,
        })
        .ok_or_else(|| "mixed fixture has no managed Project root".to_string())?;
    if accepted
        .roots
        .iter()
        .filter(|root| matches!(root, crate::db::ProjectRootIntent::ManagedGit { .. }))
        .count()
        != 1
    {
        return Err("mixed publication fixture requires exactly one managed root".into());
    }
    let repo_lock =
        RepositoryMutationLock::acquire(Path::new(&managed_root)).map_err(|error| error.0)?;
    let workspace_lock =
        super::project_workspace_composition::acquire_workspace_effect_lock(&authority, &parent)
            .map_err(|error| error.to_string())?;
    let pins = resolve_project_root_pins(manager, claimed, accepted).await?;
    let managed_path = plan.roots[managed_ordinal]
        .managed_checkout_path
        .as_deref()
        .ok_or_else(|| "managed root has no durable checkout path".to_string())?;
    if managed_root == managed_path {
        return Err("managed checkout must differ from source".into());
    }
    let (expected_oid, _) = pins[managed_ordinal]
        .as_ref()
        .ok_or_else(|| "managed root has no resolved pin".to_string())?;
    let (managed_ready, observed_managed) = observe_ready_managed_project_root_with_lock(
        manager,
        claimed,
        managed_ordinal,
        &managed_root,
        managed_path,
        expected_oid,
        &repo_lock,
    )
    .await?;
    let mut roots = Vec::with_capacity(accepted.roots.len());
    for (ordinal, root) in accepted.roots.iter().enumerate() {
        if ordinal == managed_ordinal {
            roots.push(managed_ready.clone());
        } else {
            roots.push(
                observe_ready_project_root(
                    manager,
                    claimed,
                    accepted,
                    ordinal,
                    root,
                    pins[ordinal].as_ref(),
                    plan.roots[ordinal].managed_checkout_path.as_deref(),
                )
                .await?,
            );
        }
    }
    let readiness = verify_complete_project_readiness(manager, claimed, accepted, roots).await?;
    if &readiness != initial_readiness {
        return Err("locked readiness differs from worker readiness".into());
    }
    let entries = project_composition_link_entries(&plan, &readiness)?;
    let receipts = db
        .project_composition_link_receipts(request_id, &claimed.claim, &authority, &stage_identity)
        .await
        .map_err(|error| error.to_string())?
        .receipts()
        .to_vec();
    if receipts.len() != entries.len()
        || receipts
            .iter()
            .map(|receipt| (&receipt.entry_path, &receipt.target_path))
            .ne(entries.iter().map(|(entry, target)| (entry, target)))
    {
        return Err("composition link receipts differ from ready entries".into());
    }
    super::project_workspace_composition::validate_project_composition_link_inventory(
        &authority,
        &parent,
        &stage_identity,
        &receipts,
    )?;
    let mut managed_roots = Vec::new();
    for ((planned, ready), (_, target)) in plan.roots.iter().zip(&readiness.roots).zip(&entries) {
        let target_path =
            planned
                .managed_checkout_path
                .as_deref()
                .unwrap_or_else(|| match &planned.intent {
                    crate::db::ProjectRootIntent::ManagedGit { resolved, .. }
                    | crate::db::ProjectRootIntent::SharedGit { resolved, .. }
                    | crate::db::ProjectRootIntent::SharedDirectory { resolved, .. } => resolved,
                });
        if target != target_path {
            return Err("composition entry differs from its planned root".into());
        }
        verify_project_composition_target_witness(planned, ready, target_path)?;
        if matches!(ready, ReadyProjectRoot::Managed { .. }) {
            // Independently observed from the checkout under these same locks.
            validate_project_managed_retirement_target(&repo_lock, &observed_managed)?;
            managed_roots.push((planned.ordinal, observed_managed.clone()));
        }
    }
    for stage in [
        phoenix_db::ProductCreationProvisioningStage::ResolveRepository,
        phoenix_db::ProductCreationProvisioningStage::ResolveStartingPin,
        phoenix_db::ProductCreationProvisioningStage::MaterializeWorktree,
        phoenix_db::ProductCreationProvisioningStage::FinalizeAttachments,
        phoenix_db::ProductCreationProvisioningStage::CommitMetadata,
    ] {
        if !db
            .advance_product_creation_provisioning_stage(request_id, &claimed.claim, stage)
            .await
            .map_err(|error| error.to_string())?
        {
            return Err("Project claim expired during metadata advancement".into());
        }
    }
    let published_cwd = plan
        .owned_workspace_path
        .as_ref()
        .ok_or_else(|| "mixed composition has no owned workspace".to_string())?
        .clone();
    if !Path::new(&published_cwd).is_dir() {
        return Err("composed workspace is not present".into());
    }
    let target = ProductCreationTarget {
        cwd: published_cwd.clone(),
        conv_mode: ConvMode::Direct,
        authority_kind: phoenix_core::work_scope::AuthorityKind::Direct,
        environment: phoenix_core::work_scope::EnvironmentContext::ProjectComposition {
            cwd: published_cwd.clone(),
        },
        logical_base: None,
        staging_repo: None,
        staging_oid: None,
    };
    let conversation = build_product_creation_conversation(
        &claimed.job,
        &target,
        uuid::Uuid::new_v4().to_string(),
        phoenix_core::work_scope::WorkScopeId::new(),
        phoenix_time::utc_now(),
    );
    let snapshot = crate::db::ProjectCreationPublicationSnapshot {
        accepted: accepted.clone(),
        plan,
        managed_roots,
        composition_authority: Some(authority),
        composition_stage_identity: Some(stage_identity),
        link_receipts: receipts,
    };
    let input = crate::db::ProductCreationPublishInput {
        request_id: request_id.clone(),
        claim: claimed.claim.clone(),
        conversation,
        authority_kind: phoenix_core::work_scope::AuthorityKind::Direct,
        environment: target.environment,
        git_publication: None,
    };
    #[cfg(test)]
    if let Some(path) = sentinel {
        std::fs::write(path, b"unrelated original").map_err(|error| error.to_string())?;
    }
    let published = match publication_authority {
        ProjectPublicationAuthority::Disabled => {
            let _ = (&input, &snapshot);
            false
        }
        #[cfg(test)]
        ProjectPublicationAuthority::Isolated => db
            .publish_project_creation_atomically(&input, &snapshot)
            .await
            .map_err(|error| error.to_string())?,
    };
    if !published {
        return Err("Project publication did not publish the claimed job".into());
    }
    #[cfg(test)]
    println!("PRIVATE_PROJECT_SHARED_CLAIMED_PUBLISHER_COMMITTED");
    drop(workspace_lock);
    drop(repo_lock);
    let delivery_job = db
        .get_product_creation_job(request_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "published Project creation job disappeared".to_string())?;
    let delivery_claim = crate::db::ClaimedProductCreationJob {
        claim: claimed.claim.clone(),
        job: delivery_job,
    };
    deliver_published_product_creation(manager, &delivery_claim).await
}

#[cfg(test)]
struct IsolatedMixedProjectPublication {
    sentinel: Option<PathBuf>,
}

#[cfg(test)]
impl ProjectCreationPublicationHandler for IsolatedMixedProjectPublication {
    fn admit(&self, accepted: &crate::db::AcceptedProjectWorkspace) -> Result<(), String> {
        admit_isolated_mixed_project(accepted)
    }
    fn publish<'a>(
        &'a self,
        manager: &'a Arc<RuntimeManager>,
        claimed: &'a crate::db::ClaimedProductCreationJob,
        accepted: &'a crate::db::AcceptedProjectWorkspace,
        readiness: &'a CompleteProjectReadiness,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(publish_claimed_mixed_project(
            manager,
            claimed,
            accepted,
            readiness,
            ProjectPublicationAuthority::Isolated,
            self.sentinel.as_deref(),
        ))
    }
}

struct ProductionProjectCreationPublicationHandler;
impl ProjectCreationPublicationHandler for ProductionProjectCreationPublicationHandler {
    fn publish<'a>(
        &'a self,
        manager: &'a Arc<RuntimeManager>,
        claimed: &'a crate::db::ClaimedProductCreationJob,
        workspace: &'a crate::db::AcceptedProjectWorkspace,
        readiness: &'a CompleteProjectReadiness,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(publish_claimed_mixed_project(
            manager,
            claimed,
            workspace,
            readiness,
            ProjectPublicationAuthority::Disabled,
            #[cfg(test)]
            None,
        ))
    }
}

async fn process_claimed_product_creation(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<(), String> {
    #[cfg(test)]
    if std::env::var("PHOENIX_TEST_PRIVATE_PROJECTS").as_deref() == Ok("1") {
        return process_claimed_product_creation_inner(
            manager,
            claimed,
            &IsolatedMixedProjectPublication { sentinel: None },
        )
        .await;
    }
    process_claimed_product_creation_inner(
        manager,
        claimed,
        &ProductionProjectCreationPublicationHandler,
    )
    .await
}

#[cfg(test)]
async fn process_claimed_product_creation_with_test_handler<
    H: ProjectCreationPublicationHandler,
>(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    handler: &H,
) -> Result<(), String> {
    process_claimed_product_creation_inner(manager, claimed, handler).await
}

async fn process_claimed_product_creation_inner<H: ProjectCreationPublicationHandler>(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    project_handler: &H,
) -> Result<(), String> {
    use crate::db::ProductCreationProvisioningStage as Stage;
    let job = &claimed.job;
    if manager
        .db()
        .is_project_creation(&job.request_id)
        .await
        .map_err(|e| e.to_string())?
    {
        let accepted_workspace = manager
            .db()
            .claimed_project_workspace(&job.request_id, &claimed.claim)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Project claim expired before realization")?;
        project_handler.admit(&accepted_workspace)?;
        let readiness =
            observe_complete_project_readiness(manager, claimed, accepted_workspace.clone())
                .await?;
        realize_owned_project_composition(manager, claimed, &accepted_workspace, &readiness)
            .await?;
        return project_handler
            .publish(manager, claimed, &accepted_workspace, &readiness)
            .await;
    }
    let mut current_stage = job.provisioning_stage;
    let (cwd, repo_root, shared_checkout) =
        resolve_product_creation_context(manager, claimed, &mut current_stage).await?;
    let target = resolve_product_creation_target(
        manager,
        claimed,
        cwd,
        repo_root,
        shared_checkout,
        &mut current_stage,
    )
    .await?;
    checkpoint_product_creation_stage(
        manager,
        claimed,
        &mut current_stage,
        Stage::FinalizeAttachments,
    )
    .await?;
    let conversation_id = uuid::Uuid::new_v4().to_string();
    let scope_id = phoenix_core::work_scope::WorkScopeId::new();
    let now = phoenix_time::utc_now();
    let git_publication = target
        .staging_repo
        .clone()
        .zip(target.staging_oid.clone())
        .map(|(repository_root, exact_checkout_oid)| {
            crate::db::ProductCreationGitPublicationFacts {
                exact_checkout_oid,
                repository_root,
            }
        });
    let conversation =
        build_product_creation_conversation(job, &target, conversation_id, scope_id, now);
    publish_product_creation(
        manager,
        claimed,
        &mut current_stage,
        crate::db::ProductCreationPublishInput {
            request_id: job.request_id.clone(),
            claim: claimed.claim.clone(),
            conversation,
            authority_kind: target.authority_kind,
            environment: target.environment,
            git_publication,
        },
    )
    .await?;
    deliver_published_product_creation(manager, claimed).await
}

async fn expand_product_creation_objective(
    manager: &RuntimeManager,
    conversation_id: &str,
    objective: &str,
    origin: &crate::db::ProductCreationOrigin,
) -> Result<crate::send_chat_service::ExpandedDispatchMessage, String> {
    let policy = match origin {
        crate::db::ProductCreationOrigin::UnknownHistorical
        | crate::db::ProductCreationOrigin::UserApi
        | crate::db::ProductCreationOrigin::SlackGateway { .. } => {
            crate::send_chat_service::MessageExpansionPolicy::ExpandReferences
        }
        crate::db::ProductCreationOrigin::HistoricalInternal(_)
        | crate::db::ProductCreationOrigin::InternalConversation { .. }
        | crate::db::ProductCreationOrigin::FederatedConversation { .. } => {
            crate::send_chat_service::MessageExpansionPolicy::LiteralText
        }
    };
    let conversation = manager
        .db()
        .get_conversation(conversation_id)
        .await
        .map_err(|error| error.to_string())?;
    crate::send_chat_service::expand_message(
        manager.db(),
        conversation_id,
        &conversation.cwd,
        objective,
        policy,
    )
    .await
    .map_err(|error| error.to_string())
}

#[allow(clippy::too_many_lines)]
async fn enqueue_product_creation_objective(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    event: Event,
    request_fingerprint: String,
) -> Result<(), String> {
    manager
        .enqueue_product_creation_steer_message(claimed, event, &request_fingerprint)
        .await
        .map_err(|error| error.to_string())
}

async fn persist_retryable_delivery_failure(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    delivery_error: &str,
) -> Result<String, String> {
    let scheduled = manager
        .db()
        .schedule_product_creation_delivery_retry(
            &claimed.job.request_id,
            &claimed.claim,
            delivery_error,
            product_creation_now(manager),
        )
        .await
        .map_err(|db_error| {
            format!("{delivery_error}; delivery retry persistence failed: {db_error}")
        })?;
    if !scheduled {
        return Err(format!(
            "{delivery_error}; delivery retry persistence lost its claim"
        ));
    }
    manager.kick_creation_worker();
    Ok(delivery_error.to_string())
}

async fn complete_already_accepted_product_creation_delivery(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    conversation_id: &str,
) -> Result<bool, String> {
    let job = &claimed.job;
    let steering_fingerprint = manager
        .db()
        .get_steering_acceptance_fingerprint(conversation_id, &job.request_id)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(exact_fingerprint) = steering_fingerprint.as_ref().filter(|fingerprint| {
        matches!(
            fingerprint,
            phoenix_db::SteeringAcceptanceFingerprint::Exact(_)
        )
    }) {
        if manager
            .db()
            .product_creation_objective_already_durably_accepted(
                &job.request_id,
                Some(exact_fingerprint),
                &job.intent.live_intent().map_err(str::to_string)?,
            )
            .await
            .map_err(|error| error.to_string())?
        {
            let completed = manager
                .db()
                .complete_product_creation_delivery(
                    &job.request_id,
                    &claimed.claim,
                    exact_fingerprint,
                    &job.intent.live_intent().map_err(str::to_string)?,
                )
                .await
                .map_err(|error| error.to_string())?;
            if !completed {
                return Err(
                    "product creation delivery claim was lost before completion".to_string()
                );
            }
            return Ok(true);
        }
    }
    Ok(false)
}

async fn deliver_product_creation_objective(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<(), String> {
    run_product_creation_until_closed(
        manager,
        claimed,
        Box::pin(deliver_product_creation_objective_inner(manager, claimed)),
    )
    .await
}

async fn deliver_product_creation_objective_inner(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<(), String> {
    let mut current_stage = claimed.job.provisioning_stage;
    checkpoint_product_creation_stage(
        manager,
        claimed,
        &mut current_stage,
        crate::db::ProductCreationProvisioningStage::BootstrapInitialTurn,
    )
    .await?;
    let job = &claimed.job;
    job.published_product_id
        .as_ref()
        .ok_or_else(|| "delivery obligation lacked product id".to_string())?;
    let conversation_id = job
        .published_conversation_id
        .clone()
        .ok_or_else(|| "delivery obligation lacked conversation id".to_string())?;
    if complete_already_accepted_product_creation_delivery(manager, claimed, &conversation_id)
        .await?
    {
        return Ok(());
    }
    let live_intent = job.intent.live_intent().map_err(str::to_string)?;
    let images = live_intent
        .images
        .iter()
        .map(|image| crate::db::ImageData {
            data: image.data.clone(),
            media_type: image.media_type.clone(),
        })
        .collect();
    let expanded = match expand_product_creation_objective(
        manager,
        &conversation_id,
        &job.intent.objective,
        &job.intent.origin,
    )
    .await
    {
        Ok(expanded) => expanded,
        Err(error) => {
            return Err(persist_retryable_delivery_failure(manager, claimed, &error).await?);
        }
    };
    checkpoint_product_creation_stage(
        manager,
        claimed,
        &mut current_stage,
        crate::db::ProductCreationProvisioningStage::BootstrapInitialTurn,
    )
    .await?;
    let enqueue_result = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(15),
        enqueue_product_creation_objective(
            manager,
            claimed,
            Event::SteerMessage {
                origin: job.intent.origin.input_origin(),
                text: expanded.display_text,
                llm_text: expanded.llm_text,
                images,
                files: Vec::new(),
                message_id: job.request_id.clone(),
                user_agent: None,
                skill_invocation: expanded.skill_invocation,
            },
            format!("product-create:{}", job.request_id),
        ),
    )
    .await;
    if let Err(error) = enqueue_result {
        return Err(persist_retryable_delivery_failure(
            manager,
            claimed,
            &format!("product creation objective delivery timed out after 15 seconds: {error}"),
        )
        .await?);
    }
    if let Err(error) = enqueue_result.expect("checked timeout above") {
        return Err(persist_retryable_delivery_failure(manager, claimed, &error.clone()).await?);
    }
    let completed = manager
        .db()
        .complete_product_creation_delivery(
            &job.request_id,
            &claimed.claim,
            &crate::db::SteeringAcceptanceFingerprint::Exact(format!(
                "product-create:{}",
                job.request_id
            )),
            &job.intent.live_intent().map_err(str::to_string)?,
        )
        .await
        .map_err(|error| error.to_string())?;
    if !completed {
        return Err("product creation delivery claim was lost before completion".to_string());
    }
    Ok(())
}

async fn cleanup_and_retry_unpublished_product_creation(
    manager: &Arc<RuntimeManager>,
    request_id: &str,
    claim: &crate::db::ProductCreationClaim,
    fallback_job: &crate::db::ProductCreationJobRecord,
    provisioning_error: &str,
) -> Result<(), String> {
    let current = manager
        .db()
        .get_product_creation_job(request_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "product creation job disappeared after worker failure".to_string())?;
    if current.status != "claimed"
        || current.published_product_id.is_some()
        || current.published_conversation_id.is_some()
    {
        return Ok(());
    }
    let cleanup_job = if current.staging_path.is_some() {
        &current
    } else {
        fallback_job
    };
    if !manager
        .db()
        .renew_product_creation_claim(
            request_id,
            claim,
            phoenix_time::utc_now(),
            chrono::Duration::seconds(30),
        )
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(());
    }
    let reservations = manager
        .db()
        .get_product_creation_resource_reservations(request_id)
        .await
        .map_err(|error| error.to_string())?;
    let ownership_token = cleanup_job.staging_path.as_deref().and_then(|path| {
        reservations
            .iter()
            .find(|reservation| reservation.resource_identity == path)
            .and_then(|reservation| reservation.ownership_token.as_deref())
    });
    let cleaned = cleanup_unpublished_product_staging(manager, cleanup_job, ownership_token).await;
    if !cleaned {
        return Ok(());
    }
    if let Some(resource_identity) = cleanup_job.staging_path.as_deref() {
        if !manager
            .db()
            .reset_product_creation_resource_after_cleanup(
                request_id,
                claim,
                resource_identity,
                phoenix_time::utc_now(),
            )
            .await
            .map_err(|error| error.to_string())?
        {
            return Ok(());
        }
    }
    manager
        .db()
        .schedule_product_creation_retry(
            request_id,
            claim,
            provisioning_error,
            phoenix_time::utc_now(),
        )
        .await
        .map_err(|error| error.to_string())?;
    manager.kick_creation_worker();
    Ok(())
}

async fn cleanup_unpublished_product_staging(
    manager: &Arc<RuntimeManager>,
    job: &crate::db::ProductCreationJobRecord,
    ownership_token: Option<&str>,
) -> bool {
    let cleanup = cleanup_unpublished_product_staging_path(
        job.staging_path.as_deref(),
        job.staging_repo_root.as_deref(),
        ownership_token,
    )
    .await;
    if matches!(
        cleanup,
        Ok(Ok(
            StagingCleanupOutcome::Cleaned | StagingCleanupOutcome::AlreadyAbsent
        ))
    ) {
        return true;
    }
    let cleanup_error = staging_cleanup_diagnostic(&cleanup);
    manager
        .db()
        .mark_product_creation_cleanup_ambiguous(
            &job.request_id,
            &crate::db::ProductCreationClaim {
                worker_id: job.claim_worker_id.clone().unwrap_or_default(),
                token: job.claim_token.clone().unwrap_or_default(),
                generation: job.claim_generation,
                lease_until: job.claim_lease_until.unwrap_or_else(phoenix_time::utc_now),
            },
            &cleanup_error,
            phoenix_time::utc_now(),
        )
        .await
        .unwrap_or(false)
}

async fn cleanup_unpublished_product_staging_path(
    staging_path: Option<&str>,
    staging_repo_root: Option<&str>,
    ownership_token: Option<&str>,
) -> Result<Result<StagingCleanupOutcome, String>, tokio::task::JoinError> {
    let (Some(path), Some(repo_root)) = (
        staging_path.map(ToOwned::to_owned),
        staging_repo_root.map(ToOwned::to_owned),
    ) else {
        return Ok(Ok(StagingCleanupOutcome::AlreadyAbsent));
    };
    let ownership_token = ownership_token.map(ToOwned::to_owned);
    tokio::task::spawn_blocking(move || {
        let path = PathBuf::from(path);
        match path.try_exists() {
            Ok(false) => return Ok(StagingCleanupOutcome::AlreadyAbsent),
            Ok(true) => {}
            Err(error) => {
                return Err(format!(
                    "could not inspect product creation staging path {}: {error}",
                    path.display()
                ));
            }
        }
        let _lock = match RepositoryMutationLock::acquire(Path::new(&repo_root)) {
            Ok(lock) => lock,
            Err((_, _))
                if missing_repository_and_resource(Path::new(&repo_root), Path::new(&path)) =>
            {
                return Ok(StagingCleanupOutcome::AlreadyAbsent);
            }
            Err((message, _)) => return Err(message),
        };
        let Some(expected_owner) = ownership_token else {
            return Ok(StagingCleanupOutcome::OwnershipConflict(
                StagingOwnershipConflict::MissingDurableToken,
            ));
        };
        if validate_worktree_belongs_to_repository(&repo_root, &path).is_err() {
            return Ok(StagingCleanupOutcome::OwnershipConflict(
                StagingOwnershipConflict::ExistingOccupantNotProvablyOwned,
            ));
        }
        let Ok(actual_root) = crate::git_ops::run_git(&path, &["rev-parse", "--show-toplevel"])
        else {
            return Ok(StagingCleanupOutcome::OwnershipConflict(
                StagingOwnershipConflict::ExistingOccupantNotProvablyOwned,
            ));
        };
        let Ok(expected_root) = path.canonicalize() else {
            return Ok(StagingCleanupOutcome::OwnershipConflict(
                StagingOwnershipConflict::ExistingOccupantNotProvablyOwned,
            ));
        };
        if Path::new(actual_root.trim()) != expected_root {
            return Ok(StagingCleanupOutcome::OwnershipConflict(
                StagingOwnershipConflict::ExistingOccupantNotProvablyOwned,
            ));
        }
        match read_product_creation_owner_marker(&path) {
            Ok(Some(actual_owner)) if actual_owner == expected_owner => {}
            Ok(Some(_)) => {
                return Ok(StagingCleanupOutcome::OwnershipConflict(
                    StagingOwnershipConflict::OwnerMarkerMismatch,
                ));
            }
            Ok(None) => {
                return Ok(StagingCleanupOutcome::OwnershipConflict(
                    StagingOwnershipConflict::OwnerMarkerMissing,
                ));
            }
            Err(_) => {
                return Ok(StagingCleanupOutcome::OwnershipConflict(
                    StagingOwnershipConflict::OwnerMarkerUnreadable,
                ));
            }
        }
        crate::git_ops::run_git(
            Path::new(&repo_root),
            &[
                "worktree",
                "remove",
                "--force",
                path.to_string_lossy().as_ref(),
            ],
        )?;
        Ok(StagingCleanupOutcome::Cleaned)
    })
    .await
}

async fn reconcile_product_creation_cleanup(
    manager: &Arc<RuntimeManager>,
    cleanup: &crate::db::ProductCreationCleanupJob,
) -> Result<(), String> {
    reconcile_product_creation_cleanup_with_contention_hook(
        manager,
        cleanup,
        Arc::new(|| {}),
        Arc::new(|| {}),
        Arc::new(
            || -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
                Box::pin(async {})
            },
        ),
    )
    .await
}

#[allow(
    clippy::too_many_lines,
    reason = "One cleanup transaction coordinates ownership checks and durable release"
)]
async fn reconcile_product_creation_cleanup_with_contention_hook(
    manager: &Arc<RuntimeManager>,
    cleanup: &crate::db::ProductCreationCleanupJob,
    on_lock_contention: Arc<dyn Fn() + Send + Sync>,
    after_no_stage_lock: Arc<dyn Fn() + Send + Sync>,
    after_cleanup_completed: Arc<
        dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync,
    >,
) -> Result<(), String> {
    if manager
        .db()
        .is_project_creation(&cleanup.job.request_id)
        .await
        .map_err(|e| e.to_string())?
    {
        let composition = match manager
            .db()
            .project_composition_cleanup_state(cleanup)
            .await
            .map_err(|error| error.to_string())?
        {
            crate::db::ProjectCompositionCleanupLookup::ClaimExpired => return Ok(()),
            crate::db::ProjectCompositionCleanupLookup::NoAuthority => None,
            crate::db::ProjectCompositionCleanupLookup::Authority(state) => Some(*state),
        };
        if let Some(composition) = composition {
            if composition.stage_identity.is_none() {
                if !composition.no_stage_cleanup_completed {
                    let authority = composition.authority.clone();
                    let destination = PathBuf::from(&authority.workspace_path);
                    let parent = destination
                        .parent()
                        .ok_or("composition destination has no parent")?
                        .to_path_buf();
                    if !super::project_composition_parent::is_allowed_parent(
                        manager.runtime_home(),
                        &parent,
                        true,
                    ) {
                        return Err(
                            "Project composition cleanup path is outside its managed parent".into(),
                        );
                    }
                    let db = manager.db().clone();
                    let cleanup_owned = cleanup.clone();
                    let after_no_stage_lock = after_no_stage_lock.clone();
                    let admission = manager.acquire_local_authority_pass().map_err(|()| {
                    "Project composition cleanup rejected after fatal local authority closure".to_string()
                })?;
                    let result = run_admitted_blocking(admission, move || {
                    let lock = super::project_workspace_composition::acquire_workspace_lock_for_cleanup_with_contention_hook(
                        &authority, &parent, &destination, move || on_lock_contention(),
                    )?;
                    after_no_stage_lock();
                    let runtime = tokio::runtime::Handle::current();
                    let fresh = match runtime.block_on(db.project_composition_cleanup_state(&cleanup_owned))
                        .map_err(|error| error.to_string())? {
                        crate::db::ProjectCompositionCleanupLookup::Authority(state) => *state,
                        crate::db::ProjectCompositionCleanupLookup::ClaimExpired => return Err("Project cleanup claim expired before no-stage observation".into()),
                        crate::db::ProjectCompositionCleanupLookup::NoAuthority => return Err("Project composition authority disappeared before no-stage observation".into()),
                    };
                    if fresh.authority != authority || fresh.stage_identity.is_some() {
                        return Err("Project composition cleanup authority changed before no-stage observation".into());
                    }
                    if fresh.no_stage_cleanup_completed {
                        return Ok::<_, super::project_workspace_composition::CompositionCleanupError>(true);
                    }
                    super::project_workspace_composition::validate_no_stage_for_cleanup(&authority, &parent)?;
                    runtime.block_on(db.complete_project_composition_no_stage_cleanup(&cleanup_owned, &authority))
                        .map_err(|error| error.to_string())
                        .and_then(|completed| if completed { Ok(()) } else { Err("Project cleanup claim expired after no-stage observation".into()) })?;
                    drop(lock);
                    Ok(true)
                }).await.map_err(|error| format!("Project no-stage cleanup join failed: {error}"))?;
                    match result {
                    Ok(_) => {}
                    Err(super::project_workspace_composition::CompositionCleanupError::Conflict(error)) => {
                        manager.db().mark_claimed_product_creation_cleanup_ambiguous(
                            cleanup, &format!("Project composition cleanup ownership conflict: {error}"), product_creation_now(manager),
                        ).await.map_err(|error| error.to_string())?;
                        return Ok(());
                    }
                    Err(super::project_workspace_composition::CompositionCleanupError::Retryable(error)) => return Err(format!("Project composition cleanup will retry: {error}")),
                }
                    after_cleanup_completed().await;
                }
            } else {
                let stage_identity = composition.stage_identity.clone().expect("checked above");
                if !composition.cleanup_completed {
                    let authority = composition.authority.clone();
                    let identity = stage_identity.clone();
                    let destination = PathBuf::from(&authority.workspace_path);
                    let parent = destination
                        .parent()
                        .ok_or("composition destination has no parent")?
                        .to_path_buf();
                    if !super::project_composition_parent::is_allowed_parent(
                        manager.runtime_home(),
                        &parent,
                        true,
                    ) {
                        return Err(
                            "Project composition cleanup path is outside its managed parent".into(),
                        );
                    }
                    let db = manager.db().clone();
                    let cleanup_owned = cleanup.clone();
                    let cleanup_admission = manager.acquire_local_authority_pass().map_err(|()| {
                    "Project composition cleanup rejected after fatal local authority closure"
                        .to_string()
                })?;
                    let on_lock_contention = on_lock_contention.clone();
                    let after_cleanup_completed = after_cleanup_completed.clone();
                    let removed =
                    run_admitted_blocking(cleanup_admission, move || {
                        let lock = super::project_workspace_composition::acquire_workspace_lock_for_cleanup_with_contention_hook(
                            &authority,
                            &parent,
                            &destination,
                            move || on_lock_contention(),
                        )?;
                        let runtime = tokio::runtime::Handle::current();
                        let fresh = match runtime
                            .block_on(db.project_composition_cleanup_state(&cleanup_owned))
                            .map_err(|error| error.to_string())?
                        {
                            crate::db::ProjectCompositionCleanupLookup::Authority(state) => *state,
                            crate::db::ProjectCompositionCleanupLookup::ClaimExpired => {
                                return Err("Project cleanup claim expired before deletion intent".into());
                            }
                            crate::db::ProjectCompositionCleanupLookup::NoAuthority => {
                                return Err("Project composition authority disappeared before deletion intent".into());
                            }
                        };
                        if fresh.authority != authority
                            || fresh.stage_identity.as_ref() != Some(&identity)
                        {
                            return Err("Project composition cleanup authority changed while acquiring its lock".into());
                        }
                        let prior_cleanup_intent = fresh.cleanup_intent;
                        super::project_workspace_composition::validate_owned_for_cleanup(
                            &authority,
                            &parent,
                            &identity,
                            prior_cleanup_intent,
                        )?;
                        if !runtime
                            .block_on(db.authorize_project_composition_cleanup(
                                &cleanup_owned,
                                &authority,
                                &identity,
                            ))
                            .map_err(|error| error.to_string())?
                        {
                            return Err("Project cleanup claim expired before deletion intent".into());
                        }
                        // The prior intent is refreshed only after the filesystem lock, so a
                        // concurrent claimant cannot make this worker infer ownership from stale state.
                        let current = match runtime
                            .block_on(db.project_composition_cleanup_state(&cleanup_owned))
                            .map_err(|error| error.to_string())?
                        {
                            crate::db::ProjectCompositionCleanupLookup::Authority(state) => *state,
                            crate::db::ProjectCompositionCleanupLookup::ClaimExpired => {
                                return Err("Project cleanup claim expired after deletion intent".into());
                            }
                            crate::db::ProjectCompositionCleanupLookup::NoAuthority => {
                                return Err("Project composition authority disappeared after deletion intent".into());
                            }
                        };
                        if current.authority != authority
                            || current.stage_identity.as_ref() != Some(&identity)
                        {
                            return Err("Project composition cleanup authority changed after deletion intent".into());
                        }
                        super::project_workspace_composition::remove_owned(
                            &authority,
                            &parent,
                            &identity,
                            current.cleanup_intent,
                        )?;
                        if !runtime
                            .block_on(
                                db.complete_project_composition_cleanup(&cleanup_owned, &identity),
                            )
                            .map_err(|error| error.to_string())?
                        {
                            return Err("Project cleanup claim expired after filesystem removal".into());
                        }
                        runtime.block_on(after_cleanup_completed());
                        drop(lock);
                        Ok::<_, super::project_workspace_composition::CompositionCleanupError>(())
                    })
                    .await
                    .map_err(|error| format!("Project composition cleanup join failed: {error}"))?;
                    if let Err(error) = removed {
                        match error {
                        super::project_workspace_composition::CompositionCleanupError::Conflict(error) => {
                            manager
                                .db()
                                .mark_claimed_product_creation_cleanup_ambiguous(
                                    cleanup,
                                    &format!("Project composition cleanup ownership conflict: {error}"),
                                    product_creation_now(manager),
                                )
                                .await
                                .map_err(|db_error| db_error.to_string())?;
                            return Ok(());
                        }
                        super::project_workspace_composition::CompositionCleanupError::Retryable(error) => {
                            return Err(format!("Project composition cleanup will retry: {error}"));
                        }
                    }
                    }
                }
            }
        }
        if cleanup
            .reservations
            .iter()
            .any(|reservation| reservation.status != "released")
        {
            manager.db().mark_claimed_product_creation_cleanup_ambiguous(
                cleanup,
                "Project resources other than the exact composition stage require aggregate-aware recovery",
                product_creation_now(manager),
            ).await.map_err(|e| e.to_string())?;
            return Ok(());
        }
    }
    for reservation in &cleanup.reservations {
        if reservation.status == "released" {
            continue;
        }
        let cleaned = cleanup_unpublished_product_staging_path(
            Some(&reservation.resource_identity),
            Some(&reservation.repository_identity),
            reservation.ownership_token.as_deref(),
        )
        .await
        .map_err(|error| error.to_string())??;
        if let StagingCleanupOutcome::OwnershipConflict(conflict) = cleaned {
            let cleanup_error = staging_ownership_conflict_diagnostic(conflict);
            if !manager
                .db()
                .mark_product_creation_resource_cleanup_conflict(
                    cleanup,
                    &reservation.id,
                    phoenix_time::utc_now(),
                )
                .await
                .map_err(|error| error.to_string())?
            {
                return Ok(());
            }
            manager
                .db()
                .mark_claimed_product_creation_cleanup_ambiguous(
                    cleanup,
                    cleanup_error,
                    phoenix_time::utc_now(),
                )
                .await
                .map_err(|error| error.to_string())?;
            return Ok(());
        }
        let released = manager
            .db()
            .release_product_creation_resource(cleanup, &reservation.id, phoenix_time::utc_now())
            .await
            .map_err(|error| error.to_string())?;
        if !released {
            return Ok(());
        }
    }
    if !manager
        .db()
        .finish_product_creation_cleanup(cleanup, phoenix_time::utc_now())
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(());
    }
    Ok(())
}

async fn process_product_creation_until_closed(
    manager: &Arc<RuntimeManager>,
    claimed: crate::db::ClaimedProductCreationJob,
) -> Result<(), String> {
    run_product_creation_until_closed(
        manager,
        &claimed,
        Box::pin(process_claimed_product_creation(manager, &claimed)),
    )
    .await
}

#[cfg(test)]
#[derive(Clone)]
pub(super) struct ClaimGuardPolicy {
    heartbeats: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<()>>>,
    renewed: tokio::sync::mpsc::UnboundedSender<chrono::DateTime<chrono::Utc>>,
}

#[cfg(test)]
impl ClaimGuardPolicy {
    fn observe_renewal(&self, renewed_at: chrono::DateTime<chrono::Utc>) {
        let _ = self.renewed.send(renewed_at);
    }
}

fn product_creation_now(manager: &RuntimeManager) -> chrono::DateTime<chrono::Utc> {
    #[cfg(test)]
    if let Some(now) = manager.db().test_product_creation_now() {
        return now;
    }
    let _ = manager;
    phoenix_time::utc_now()
}

async fn run_product_creation_until_closed(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    processing: impl std::future::Future<Output = Result<(), String>>,
) -> Result<(), String> {
    let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
        "product creation rejected after fatal local authority closure".to_string()
    })?;
    let request_id = &claimed.job.request_id;
    let claim = &claimed.claim;
    let (lease, heartbeat_interval) = (chrono::Duration::seconds(30), Duration::from_secs(10));
    #[cfg(test)]
    let policy = manager
        .product_creation_claim_guard_policy
        .lock()
        .unwrap()
        .clone();
    let renewed_at = product_creation_now(manager);
    let mut fatal = manager.fatal_local_authority_receiver();
    if !manager
        .db()
        .renew_product_creation_claim(request_id, claim, renewed_at, lease)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err("product creation claim was lost before processing".to_string());
    }
    #[cfg(test)]
    if let Some(policy) = &policy {
        policy.observe_renewal(renewed_at);
    }
    let heartbeat = tokio::sync::Mutex::new(phoenix_time::timer::interval(heartbeat_interval));
    every_heartbeat(&heartbeat).await;
    let driven = drive_while_renewing(
        processing,
        async {
            crate::tls::wait_for_fatal_local_authority(&mut fatal).await;
        },
        || async {
            #[cfg(test)]
            if let Some(policy) = &policy {
                policy
                    .heartbeats
                    .lock()
                    .await
                    .recv()
                    .await
                    .expect("test must retain the heartbeat controller until work ends");
                return Some(
                    manager
                        .db()
                        .test_product_creation_now()
                        .expect("controlled heartbeat requires the shared creation clock"),
                );
            }
            every_heartbeat(&heartbeat).await;
            None::<chrono::DateTime<chrono::Utc>>
        },
        |renewed_at: Option<chrono::DateTime<chrono::Utc>>| {
            let renewed_at = renewed_at.unwrap_or_else(phoenix_time::utc_now);
            #[cfg(test)]
            let policy = policy.clone();
            async move {
                let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
                    "product creation claim renewal rejected after fatal local authority closure"
                        .to_string()
                })?;
                let renewed = manager
                    .db()
                    .renew_product_creation_claim(request_id, claim, renewed_at, lease)
                    .await
                    .map_err(|error| error.to_string())?;
                if !renewed {
                    return Err(
                        "product creation claim was lost during heartbeat renewal".to_string()
                    );
                }
                #[cfg(test)]
                if let Some(policy) = &policy {
                    policy.observe_renewal(renewed_at);
                }
                Ok(())
            }
        },
    )
    .await;
    match driven {
        Driven::Finished(result) => result,
        Driven::Closed => {
            Err("product creation stopped after fatal local authority closure".to_string())
        }
        Driven::NotRenewed(error) => Err(error),
    }
}

async fn every_heartbeat(heartbeat: &tokio::sync::Mutex<phoenix_time::timer::Interval>) {
    heartbeat.lock().await.tick().await;
}

enum Driven<T, E> {
    Finished(T),
    Closed,
    NotRenewed(E),
}

/// Runs a claimed job while its claim is renewed. The job is polled while a renewal
/// waits, because it may own the connection that renewal needs. A renewal that has
/// started is always seen to its end, also when the job finishes or the owner closes.
async fn drive_while_renewing<T, E, Tick, TickFuture, RenewFuture>(
    processing: impl std::future::Future<Output = T>,
    closure: impl std::future::Future<Output = ()>,
    mut next_tick: impl FnMut() -> TickFuture,
    mut renew: impl FnMut(Tick) -> RenewFuture,
) -> Driven<T, E>
where
    TickFuture: std::future::Future<Output = Tick>,
    RenewFuture: std::future::Future<Output = Result<(), E>>,
{
    let mut job = Some(Box::pin(processing));
    let mut closure = std::pin::pin!(closure);
    loop {
        let tick = tokio::select! {
            biased;
            () = &mut closure => return Driven::Closed,
            result = job.as_mut().expect("unfinished job") => return Driven::Finished(result),
            tick = next_tick() => tick,
        };
        let mut renewal = std::pin::pin!(renew(tick));
        let mut finished = None;
        let mut closed = false;
        let renewed = loop {
            tokio::select! {
                biased;
                () = &mut closure, if !closed => {
                    closed = true;
                    job = None;
                }
                result = async { job.as_mut().expect("guarded job").await }, if job.is_some() => {
                    job = None;
                    finished = Some(result);
                }
                renewed = &mut renewal => break renewed,
            }
        };
        match (finished, closed, renewed) {
            (Some(result), _, _) => return Driven::Finished(result),
            (None, true, _) => return Driven::Closed,
            (None, false, Err(error)) => return Driven::NotRenewed(error),
            (None, false, Ok(())) => {}
        }
    }
}

fn run_git_with_timeout(
    repo_root: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    crate::git_ops::run_git_bounded(repo_root, args, timeout)
}

pub(crate) fn discover_product_repository(cwd: &Path) -> Result<Option<String>, String> {
    match crate::git_ops::run_git_with_env(
        cwd,
        &["rev-parse", "--show-toplevel"],
        &[("LC_ALL", "C")],
    ) {
        Ok(root) => Path::new(root.trim())
            .canonicalize()
            .map(|path| Some(path.to_string_lossy().to_string()))
            .map_err(|error| format!("could not canonicalize repository checkout root: {error}")),
        Err(error) if error.contains("not a git repository") => Ok(None),
        Err(error) => Err(format!("could not determine repository context: {error}")),
    }
}

fn git_common_dir_for_repository_root(repo_root: &Path) -> Result<String, String> {
    crate::git_ops::run_git(
        repo_root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map(|value| value.trim().to_string())
}

fn validate_detached_worktree(worktree_path: &Path, expected_oid: &str) -> Result<(), String> {
    let head = crate::git_ops::run_git(worktree_path, &["rev-parse", "HEAD"])?;
    if head.trim() != expected_oid {
        return Err(format!(
            "worktree HEAD {} does not match expected commit {expected_oid}",
            head.trim()
        ));
    }
    if crate::git_ops::run_git(worktree_path, &["symbolic-ref", "-q", "HEAD"]).is_ok() {
        return Err("worktree must remain detached".to_string());
    }
    Ok(())
}

#[allow(
    dead_code,
    reason = "Project worktree evidence is retained for the unwired retirement seam"
)]
struct ObservedProjectWorktree {
    reservation_id: String,
    request_id: String,
    ordinal: i64,
    generation: i64,
    repository: PathBuf,
    destination: PathBuf,
    oid: String,
    token: String,
    identity: crate::db::project_root_capture::DirectoryIdentity,
    registration: ProjectManagedRegistrationWitness,
}

impl ObservedProjectWorktree {
    fn target(&self) -> Result<ProjectManagedRetirementTarget, String> {
        Ok(ProjectManagedRetirementTarget {
            repository: self
                .repository
                .to_str()
                .ok_or("repository is not UTF-8")?
                .into(),
            destination: self
                .destination
                .to_str()
                .ok_or("destination is not UTF-8")?
                .into(),
            oid: self.oid.clone(),
            token: self.token.clone(),
            identity: self.identity.clone(),
            registration: Some(self.registration.clone()),
        })
    }
}

#[derive(Clone, Copy)]
struct ProjectWorktreeObservationInput<'a> {
    reservation: &'a crate::db::ProductCreationResourceReservation,
    request_id: &'a str,
    ordinal: i64,
    generation: i64,
}

/// The repository mutation lock is held while the registration and marker are observed.
fn observe_registered_project_worktree(
    lock: &RepositoryMutationLock,
    input: &ProjectWorktreeObservationInput<'_>,
    repository: &Path,
    destination: &Path,
    expected_oid: &str,
) -> Result<ObservedProjectWorktree, String> {
    let ProjectWorktreeObservationInput {
        reservation,
        request_id,
        ordinal,
        generation,
    } = *input;
    let repository = std::fs::canonicalize(repository).map_err(|e| e.to_string())?;
    let actual = std::fs::canonicalize(destination).map_err(|e| e.to_string())?;
    if actual != destination
        || reservation.request_id != request_id
        || reservation.generation != generation
        || Path::new(&reservation.repository_identity) != repository
        || Path::new(&reservation.resource_identity) != destination
    {
        return Err("project worktree reservation identity mismatch".into());
    }
    let (token, identity, registration) = verify_project_managed_checkout_witness(
        lock,
        &repository,
        destination,
        expected_oid,
        reservation.ownership_token.as_deref(),
        None,
    )?;
    Ok(ObservedProjectWorktree {
        reservation_id: reservation.id.clone(),
        request_id: request_id.into(),
        ordinal,
        generation,
        repository,
        destination: actual,
        oid: expected_oid.into(),
        token,
        identity,
        registration,
    })
}

/// Validates the creation-side ownership and physical checkout witness used for a managed Project root.
/// The caller holds the repository mutation lock throughout this observation and retirement.
pub(crate) fn validate_project_managed_retirement_target(
    lock: &RepositoryMutationLock,
    target: &crate::db::ProjectManagedRetirementTarget,
) -> Result<(), String> {
    let expected = target
        .registration
        .as_ref()
        .ok_or("managed retirement target lacks a durable registration witness")?;
    let (_, _, registration) = verify_project_managed_checkout_witness(
        lock,
        Path::new(&target.repository),
        Path::new(&target.destination),
        &target.oid,
        Some(&target.token),
        Some(&target.identity),
    )?;
    if &registration != expected {
        return Err("managed retirement target registration changed".into());
    }
    Ok(())
}

fn observe_project_managed_registration(
    common: &Path,
    destination: &Path,
) -> Result<ProjectManagedRegistrationWitness, String> {
    let dot_git = destination.join(".git");
    let (_, gitfile) = phoenix_core::git::read_worktree_registration_file(&dot_git)
        .map_err(|error| error.to_string())?;
    let admin = std::str::from_utf8(&gitfile)
        .map_err(|error| error.to_string())?
        .strip_prefix("gitdir: ")
        .ok_or("Project checkout does not name a Git administrative directory")?
        .trim_end_matches(['\r', '\n']);
    let admin = Path::new(admin);
    let parent = common.join("worktrees");
    if admin.parent() != Some(parent.as_path())
        || std::fs::canonicalize(admin)
            .map_err(|error| error.to_string())?
            .as_os_str()
            != admin.as_os_str()
        || !parent
            .symlink_metadata()
            .map_err(|error| error.to_string())?
            .is_dir()
        || !admin
            .symlink_metadata()
            .map_err(|error| error.to_string())?
            .is_dir()
    {
        return Err(
            "Project Git administrative directory is not a canonical direct child of worktrees"
                .into(),
        );
    }
    let (_, backlink) = phoenix_core::git::read_worktree_registration_file(&admin.join("gitdir"))
        .map_err(|error| error.to_string())?;
    let dot_git = dot_git
        .to_str()
        .ok_or("Project checkout .git path is not UTF-8")?;
    if backlink != format!("{dot_git}\n").as_bytes() {
        return Err("Project Git registration backlink does not exactly name the checkout".into());
    }
    let name = admin
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Project Git administrative directory name is not UTF-8")?;
    let identity = crate::db::project_root_capture::DirectoryIdentity::observe(admin)
        .map_err(|error| error.to_string())?;
    ProjectManagedRegistrationWitness::new(name.into(), identity).map_err(|error| error.to_string())
}

fn verify_project_managed_checkout_witness(
    lock: &RepositoryMutationLock,
    repository: &Path,
    destination: &Path,
    expected_oid: &str,
    ownership_token: Option<&str>,
    expected_identity: Option<&crate::db::project_root_capture::DirectoryIdentity>,
) -> Result<
    (
        String,
        crate::db::project_root_capture::DirectoryIdentity,
        ProjectManagedRegistrationWitness,
    ),
    String,
> {
    let repository = std::fs::canonicalize(repository).map_err(|e| e.to_string())?;
    let actual = std::fs::canonicalize(destination).map_err(|e| e.to_string())?;
    if actual != destination {
        return Err("project worktree destination identity mismatch".into());
    }
    let root_common = std::fs::canonicalize(git_common_dir_for_repository_root(&repository)?)
        .map_err(|e| e.to_string())?;
    let worktree_common = std::fs::canonicalize(git_common_dir_for_repository_root(destination)?)
        .map_err(|e| e.to_string())?;
    if root_common != worktree_common {
        return Err("project worktree belongs to another repository".into());
    }
    let lock_common = lock
        .lock_path
        .parent()
        .ok_or_else(|| "repository mutation lock has no parent directory".to_string())?;
    let lock_common = std::fs::canonicalize(lock_common).map_err(|e| e.to_string())?;
    if root_common != lock_common {
        return Err("repository mutation lock does not match captured repository".into());
    }
    let listing = crate::git_ops::run_git(&repository, &["worktree", "list", "--porcelain", "-z"])?;
    let registered = listing
        .split('\0')
        .filter_map(|field| field.strip_prefix("worktree "))
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .any(|path| path == actual);
    if !registered {
        return Err("project worktree is not registered to the captured repository".into());
    }
    let token =
        verify_existing_product_creation_staging(destination, expected_oid, ownership_token)?;
    let identity = crate::db::project_root_capture::DirectoryIdentity::observe(destination)
        .map_err(|e| e.to_string())?;
    if expected_identity.is_some_and(|expected| &identity != expected) {
        return Err("managed retirement target physical identity changed".into());
    }
    let registration = observe_project_managed_registration(&root_common, destination)?;
    Ok((token, identity, registration))
}

fn verify_existing_product_creation_staging(
    path: &Path,
    expected_oid: &str,
    persisted_ownership_token: Option<&str>,
) -> Result<String, String> {
    validate_detached_worktree(path, expected_oid)?;
    let expected = persisted_ownership_token
        .ok_or_else(|| "existing staging occupant lacked durable ownership".to_string())?;
    match read_product_creation_owner_marker(path)? {
        Some(actual) if actual == expected => Ok(expected.to_string()),
        _ => Err("existing staging occupant did not match durable ownership".to_string()),
    }
}

fn product_creation_owner_marker_path(worktree_path: &Path) -> Result<PathBuf, String> {
    let git_dir = crate::git_ops::run_git(
        worktree_path,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )?;
    Ok(PathBuf::from(git_dir.trim()).join(PRODUCT_CREATION_OWNER_MARKER))
}

fn write_project_creation_owner_witness(path: &Path, token: &str) -> Result<(), String> {
    use std::io::Write;
    if token.trim().is_empty() {
        return Err("Project ownership token was empty".into());
    }
    let marker = product_creation_owner_marker_path(path)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
        .map_err(|e| format!("could not create Project ownership witness: {e}"))?;
    file.write_all(token.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("could not persist Project ownership witness: {e}"))?;
    std::fs::File::open(marker.parent().ok_or("Project witness has no parent")?)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| format!("could not persist Project witness directory: {e}"))?;
    Ok(())
}

fn write_product_creation_owner_marker(
    worktree_path: &Path,
    ownership_token: &str,
) -> Result<(), String> {
    if ownership_token.trim().is_empty() {
        return Err("product creation ownership token was empty".to_string());
    }
    std::fs::write(
        product_creation_owner_marker_path(worktree_path)?,
        ownership_token.as_bytes(),
    )
    .map_err(|error| format!("could not write product creation owner marker: {error}"))
}

fn read_product_creation_owner_marker(worktree_path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(product_creation_owner_marker_path(worktree_path)?) {
        Ok(token) => Ok(Some(token)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "could not read product creation owner marker: {error}"
        )),
    }
}

fn ensure_phoenix_staging_ignored(repo_root: &Path) -> Result<(), String> {
    let common_dir = crate::git_ops::run_git(repo_root, &["rev-parse", "--git-common-dir"])?;
    let common_dir = PathBuf::from(common_dir.trim());
    let common_dir = if common_dir.is_absolute() {
        common_dir
    } else {
        repo_root.join(common_dir)
    };
    let exclude_path = common_dir.join("info").join("exclude");
    std::fs::create_dir_all(
        exclude_path
            .parent()
            .ok_or_else(|| "git exclude path had no parent".to_string())?,
    )
    .map_err(|error| error.to_string())?;
    let existing = std::fs::read_to_string(&exclude_path).unwrap_or_default();
    if !existing.lines().any(|line| line.trim() == "/.phoenix/") {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&exclude_path)
            .map_err(|error| error.to_string())?;
        if !existing.is_empty() && !existing.ends_with('\n') {
            writeln!(file).map_err(|error| error.to_string())?;
        }
        writeln!(file, "/.phoenix/").map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn strict_product_creation_pin(repo_root: &Path) -> Result<(String, String), String> {
    let _lock = RepositoryMutationLock::acquire(repo_root).map_err(|e| e.0)?;
    strict_product_creation_pin_locked(repo_root)
}

fn strict_product_creation_pin_locked(repo_root: &Path) -> Result<(String, String), String> {
    let remotes = crate::git_ops::run_git(repo_root, &["remote"])
        .map_err(|error| format!("could not inspect configured remotes: {error}"))?;
    if remotes.lines().any(|remote| remote.trim() == "origin") {
        let stdout = run_git_with_timeout(
            repo_root,
            &["ls-remote", "--symref", "origin", "HEAD"],
            Duration::from_secs(30),
        )
        .map_err(|error| format!("could not discover origin default: {error}"))?;
        let branch = stdout
            .lines()
            .find_map(|line| line.strip_prefix("ref: refs/heads/"))
            .and_then(|line| line.split_whitespace().next())
            .ok_or_else(|| {
                "origin did not advertise an authoritative default branch".to_string()
            })?;
        run_git_with_timeout(
            repo_root,
            &[
                "fetch",
                "origin",
                "--no-tags",
                &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}"),
            ],
            Duration::from_secs(30),
        )?;
        let oid = crate::git_ops::run_git(
            repo_root,
            &[
                "rev-parse",
                &format!("refs/remotes/origin/{branch}^{{commit}}"),
            ],
        )?;
        return Ok((oid.trim().to_string(), branch.to_string()));
    }
    let oid = crate::git_ops::run_git(repo_root, &["rev-parse", "refs/heads/main^{commit}"])
        .map_err(|_| "repository has no origin and no local refs/heads/main".to_string())?;
    Ok((oid.trim().to_string(), "main".to_string()))
}

pub(crate) fn resolve_creation_model(
    registry: &ModelRegistry,
    explicit_model: Option<&str>,
) -> Result<String, String> {
    if let Some(model) = explicit_model {
        return registry.resolve_model_id(model);
    }

    Ok(registry.default_model_id())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreationDrainControl {
    Continue,
    StopDrain,
}

async fn drain_claimed_jobs<Admission, Guard, Job, Claim, ClaimFuture, Process, ProcessFuture>(
    mut admit: Admission,
    mut claim: Claim,
    mut process: Process,
) -> Result<(), String>
where
    Admission: FnMut() -> Result<Guard, ()>,
    Claim: FnMut() -> ClaimFuture,
    ClaimFuture: std::future::Future<Output = Result<Option<Job>, String>>,
    Process: FnMut(Job) -> ProcessFuture,
    ProcessFuture: std::future::Future<Output = CreationDrainControl>,
{
    loop {
        let Ok(owner) = admit() else {
            return Ok(());
        };
        let job = claim().await?;
        let Some(job) = job else {
            return Ok(());
        };
        let control = process(job).await;
        drop(owner);
        if matches!(control, CreationDrainControl::StopDrain) {
            return Ok(());
        }
    }
}

pub(crate) async fn run_admitted_blocking<R, F>(
    admitted: crate::runtime::AdmittedOperation,
    operation: F,
) -> Result<R, tokio::task::JoinError>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let _admitted = admitted;
        operation()
    })
    .await
}

async fn handle_claimed_creation_failure(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    error: &str,
) -> Result<(), String> {
    if manager
        .db()
        .is_project_creation(&claimed.job.request_id)
        .await
        .map_err(|e| e.to_string())?
    {
        let recorded = manager
            .db()
            .mark_product_creation_cleanup_ambiguous(
                &claimed.job.request_id,
                &claimed.claim,
                &format!("Project realization blocked; resources retained for inspection: {error}"),
                product_creation_now(manager),
            )
            .await
            .map_err(|e| e.to_string())?;
        if !recorded {
            tracing::warn!(request_id = %claimed.job.request_id, "Project claim lost before blocker could be recorded");
        }
        return Ok(());
    }
    cleanup_and_retry_unpublished_product_creation(
        manager,
        &claimed.job.request_id,
        &claimed.claim,
        &claimed.job,
        error,
    )
    .await
}

#[allow(clippy::too_many_lines)]
pub(crate) async fn drain_pending_jobs(manager: &Arc<RuntimeManager>) -> Result<(), String> {
    let worker_id = CreationWorkerId(format!("creation-worker-{}", uuid::Uuid::new_v4()));
    let Ok(_product_authority) = manager.acquire_local_authority_pass() else {
        return Ok(());
    };
    while let Some(delivery) = manager
        .db()
        .claim_next_product_creation_delivery(
            &worker_id.0,
            &uuid::Uuid::new_v4().to_string(),
            phoenix_time::utc_now(),
            chrono::Duration::seconds(30),
        )
        .await
        .map_err(|error| error.to_string())?
    {
        if Box::pin(deliver_product_creation_objective(manager, &delivery))
            .await
            .is_err()
        {
            break;
        }
    }
    loop {
        #[cfg(test)]
        let isolated_mode = std::env::var("PHOENIX_TEST_PRIVATE_PROJECTS").as_deref() == Ok("1")
            && std::env::var("PHOENIX_TEST_CREATION_CLAIM_LIMIT_ONE").as_deref() == Ok("1");
        #[cfg(test)]
        let isolated_guard = if isolated_mode {
            Some(ISOLATED_CREATION_CLAIM_LOCK.lock().await)
        } else {
            None
        };
        #[cfg(test)]
        if isolated_mode && ISOLATED_CREATION_CLAIMS.load(std::sync::atomic::Ordering::SeqCst) >= 1
        {
            break;
        }
        let Some(claimed) = manager
            .db()
            .claim_next_product_creation(
                &worker_id.0,
                &uuid::Uuid::new_v4().to_string(),
                phoenix_time::utc_now(),
                chrono::Duration::seconds(30),
            )
            .await
            .map_err(|error| error.to_string())?
        else {
            break;
        };
        #[cfg(test)]
        if isolated_mode {
            ISOLATED_CREATION_CLAIMS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        #[cfg(test)]
        drop(isolated_guard);
        if let Err(error) = Box::pin(process_product_creation_until_closed(
            manager,
            claimed.clone(),
        ))
        .await
        {
            handle_claimed_creation_failure(manager, &claimed, &error).await?;
        }
    }
    loop {
        let Some(cleanup) = manager
            .db()
            .claim_next_product_creation_cleanup(
                &worker_id.0,
                &uuid::Uuid::new_v4().to_string(),
                phoenix_time::utc_now(),
                chrono::Duration::seconds(30),
            )
            .await
            .map_err(|error| error.to_string())?
        else {
            break;
        };
        let _owner = manager.acquire_local_authority_pass().map_err(|()| {
            "product creation cleanup rejected after fatal local authority closure".to_string()
        })?;
        if let Err(error) = reconcile_product_creation_cleanup(manager, &cleanup).await {
            tracing::warn!(request_id = %cleanup.job.request_id, error = %error, "product creation cleanup will retry");
            manager
                .db()
                .schedule_product_creation_cleanup_retry(
                    &cleanup,
                    phoenix_time::utc_now() + chrono::Duration::seconds(30),
                )
                .await
                .map_err(|db_error| db_error.to_string())?;
        }
    }
    loop {
        let Ok(_owner) = manager.acquire_local_authority_pass() else {
            return Ok(());
        };
        let Some(cleanup) = manager
            .db()
            .claim_next_conversation_creation_cleanup(
                &worker_id.0,
                &uuid::Uuid::new_v4().to_string(),
                phoenix_time::utc_now(),
                chrono::Duration::seconds(30),
            )
            .await
            .map_err(|error| error.to_string())?
        else {
            break;
        };
        if let Err(error) = reconcile_creation_cleanup(manager, &cleanup).await {
            tracing::warn!(job_id = %cleanup.job_id, error = %error, "conversation creation cleanup will retry");
            let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
                "creation cleanup retry rejected after fatal local authority closure".to_string()
            })?;
            manager
                .db()
                .schedule_conversation_creation_cleanup_retry(
                    &cleanup,
                    phoenix_time::utc_now() + chrono::Duration::seconds(30),
                )
                .await
                .map_err(|db_error| db_error.to_string())?;
        }
    }
    drain_claimed_jobs(
        || manager.acquire_local_authority_pass(),
        || {
            let manager = Arc::clone(manager);
            let worker_id = worker_id.clone();
            async move {
                let token = CreationClaimToken(uuid::Uuid::new_v4().to_string());
                match manager
                    .db()
                    .claim_next_conversation_creation_job(
                        &worker_id,
                        &token,
                        phoenix_time::utc_now(),
                        chrono::Duration::seconds(30),
                    )
                    .await
                    .map_err(|error| error.to_string())?
                {
                    CreationClaimOutcome::Claimed(job) => Ok(Some(*job)),
                    CreationClaimOutcome::NoEligibleJob => Ok(None),
                }
            }
        },
        |job| {
            let manager = Arc::clone(manager);
            async move {
                match process_claimed_job(&manager, job).await {
                    Ok(control) => control,
                    Err(error) => {
                        tracing::error!(error = %error, "conversation creation job processing failed");
                        CreationDrainControl::Continue
                    }
                }
            }
        },
    )
    .await
}

fn missing_repository_and_resource(repo: &Path, resource: &Path) -> bool {
    !repo.exists() && !resource.exists()
}

async fn reconcile_creation_cleanup(
    manager: &Arc<RuntimeManager>,
    cleanup: &crate::db::CreationCleanupJob,
) -> Result<(), String> {
    for reservation in &cleanup.reservations {
        if reservation.status == "released" {
            continue;
        }
        let repo = reservation.repository_identity.clone();
        let resource = reservation.resource_identity.clone();
        let reservation_id = reservation.id.clone();
        let cleanup_for_blocking = cleanup.clone();
        let db = manager.db().clone();
        let cleanup_admission = manager.acquire_local_authority_pass().map_err(|()| {
            "creation cleanup mutation rejected after fatal local authority closure".to_string()
        })?;
        run_admitted_blocking(cleanup_admission, move || -> Result<(), String> {
            let _lock = match RepositoryMutationLock::acquire(Path::new(&repo)) {
                Ok(lock) => Some(lock),
                Err((_message, _))
                    if missing_repository_and_resource(Path::new(&repo), Path::new(&resource)) =>
                {
                    None
                }
                Err((message, _)) => return Err(message),
            };
            let runtime = tokio::runtime::Handle::current();
            let reservations = runtime
                .block_on(db.get_creation_resource_reservations(&cleanup_for_blocking.job_id))
                .map_err(|error| error.to_string())?;
            let owned = reservations.iter().any(|current| {
                current.id == reservation_id
                    && current.generation == cleanup_for_blocking.generation
                    && current.status == "cleanup_required"
            });
            if !owned {
                return Ok(());
            }
            remove_owned_worktree_for_cleanup(&repo, Path::new(&resource))?;
            if let Some(branch) = temporary_creation_branch(&cleanup_for_blocking) {
                delete_temporary_creation_branch(&repo, &branch)?;
            }
            Ok(())
        })
        .await
        .map_err(|error| error.to_string())??;
        let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
            "creation resource release rejected after fatal local authority closure".to_string()
        })?;
        let outcome = manager
            .db()
            .release_creation_resource(cleanup, &reservation.id, phoenix_time::utc_now())
            .await
            .map_err(|error| error.to_string())?;
        if matches!(outcome, crate::db::CreationCasOutcome::ClaimLost) {
            return Ok(());
        }
    }
    let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
        "creation cleanup completion rejected after fatal local authority closure".to_string()
    })?;
    manager
        .db()
        .finish_conversation_creation_cleanup(cleanup, phoenix_time::utc_now())
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

async fn renew_creation_claim_with_admission(
    manager: &Arc<RuntimeManager>,
    job_id: &str,
    claim: &phoenix_core::domain::creation_protocol::CreationClaim,
) -> Result<crate::db::CreationCasOutcome, String> {
    let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
        "creation claim renewal rejected after fatal local authority closure".to_string()
    })?;
    manager
        .db()
        .renew_conversation_creation_claim(
            job_id,
            claim,
            phoenix_time::utc_now(),
            chrono::Duration::seconds(30),
        )
        .await
        .map_err(|error| error.to_string())
}

async fn process_claimed_job_until_closed<
    Process,
    ProcessFuture,
    Renew,
    RenewFuture,
    Closure,
    ClosureFuture,
>(
    processing: Process,
    mut renew: Renew,
    closure: Closure,
) -> Result<CreationDrainControl, String>
where
    Process: FnOnce() -> ProcessFuture,
    ProcessFuture: std::future::Future<Output = Result<CreationDrainControl, String>>,
    Renew: FnMut() -> RenewFuture,
    RenewFuture: std::future::Future<Output = Result<crate::db::CreationCasOutcome, String>>,
    Closure: FnOnce() -> ClosureFuture,
    ClosureFuture: std::future::Future<Output = ()>,
{
    let heartbeat = tokio::sync::Mutex::new(phoenix_time::timer::interval(
        std::time::Duration::from_secs(10),
    ));
    every_heartbeat(&heartbeat).await;
    let driven = drive_while_renewing(
        processing(),
        closure(),
        || every_heartbeat(&heartbeat),
        |()| {
            let renewal = renew();
            async move {
                match renewal.await {
                    Ok(crate::db::CreationCasOutcome::ClaimLost) => Err(Ok(())),
                    Ok(_) => Ok(()),
                    Err(error) => Err(Err(error)),
                }
            }
        },
    )
    .await;
    match driven {
        Driven::Finished(result) => result,
        Driven::Closed | Driven::NotRenewed(Ok(())) => Ok(CreationDrainControl::StopDrain),
        Driven::NotRenewed(Err(error)) => Err(error),
    }
}

async fn process_claimed_job(
    manager: &Arc<RuntimeManager>,
    job: crate::db::ConversationCreationJob,
) -> Result<CreationDrainControl, String> {
    let CreationStatus::Claimed(claim) = job.protocol.status.clone() else {
        return Err("claimed creation job lacked claim authority".to_string());
    };
    let job_id = job.id.clone();
    let mut fatal = manager.fatal_local_authority_receiver();
    Box::pin(process_claimed_job_until_closed(
        || process_job(manager, job),
        || renew_creation_claim_with_admission(manager, &job_id, &claim),
        || async move {
            crate::tls::wait_for_fatal_local_authority(&mut fatal).await;
        },
    ))
    .await
}

#[allow(clippy::too_many_lines)]
async fn process_job(
    manager: &Arc<RuntimeManager>,
    mut job: crate::db::ConversationCreationJob,
) -> Result<CreationDrainControl, String> {
    let conv_id = job.conversation_id.clone();
    let CreationStatus::Claimed(claim) = job.protocol.status.clone() else {
        return Err("claimed creation job lacked claim authority".to_string());
    };
    let message_already_exists = if let Some(message_id) = job.message_id.as_deref() {
        manager
            .db()
            .message_exists(message_id)
            .await
            .map_err(|e| e.to_string())?
    } else {
        false
    };
    if message_already_exists {
        let conversation = manager
            .db()
            .get_conversation(&conv_id)
            .await
            .map_err(|e| e.to_string())?;
        if creation_state_allows_existing_message_completion(&conversation.state) {
            let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
                "creation completion rejected after fatal local authority closure".to_string()
            })?;
            let outcome = manager
                .db()
                .complete_conversation_creation_job(&job.id, &claim, phoenix_time::utc_now())
                .await
                .map_err(|e| e.to_string())?;
            if matches!(outcome, crate::db::CreationCasOutcome::ClaimLost) {
                tracing::debug!(job_id = %job.id, generation = claim.generation, "creation completion rejected after claim loss");
            }
            return Ok(CreationDrainControl::Continue);
        }
        if matches!(conversation.state, ConvState::LlmRequesting { .. }) {
            tracing::info!(job_id = %job.id, message_id = ?job.message_id, "starting creation runtime to resume the persisted LLM request");
            let _ = manager.get_or_create(&conv_id).await?;
            return Ok(CreationDrainControl::Continue);
        }
        tracing::info!(job_id = %job.id, message_id = ?job.message_id, "replaying creation bootstrap after message persisted without state advancement");
    }

    match provision_conversation(manager, &mut job).await {
        Ok(ProvisionOutcome::SeededEmpty | ProvisionOutcome::InitialMessageSubmitted) => {
            Ok(CreationDrainControl::Continue)
        }
        Err(CreationProvisionError::FatalAuthorityDeferred) => {
            tracing::info!(job_id = %job.id, "leaving admitted creation job recoverable after fatal authority closure");
            Ok(CreationDrainControl::StopDrain)
        }
        Err(CreationProvisionError::Failed(message, kind)) => {
            if creation_error_is_retryable(&kind) && job.protocol.attempt < 4 {
                let delay_ms = crate::state_machine::creation_protocol::creation_retry_delay_ms(
                    job.protocol.attempt,
                )
                .ok_or_else(|| "retryable creation lacked configured delay".to_string())?;
                let delay = chrono::Duration::milliseconds(
                    i64::try_from(delay_ms)
                        .map_err(|_| "creation retry delay exceeds chrono range".to_string())?,
                );
                let now = phoenix_time::utc_now();
                let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
                    "creation retry rejected after fatal local authority closure".to_string()
                })?;
                let outcome = manager
                    .db()
                    .schedule_conversation_creation_retry(
                        &job.id,
                        &claim,
                        &message,
                        now,
                        now + delay,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if matches!(outcome, crate::db::CreationCasOutcome::Applied) {
                    tracing::warn!(job_id = %job.id, attempt = job.protocol.attempt, retry_at = %(now + delay), error = %message, "conversation creation retry scheduled");
                }
                return Ok(CreationDrainControl::Continue);
            }
            let failed = ConvState::CreationFailed {
                job_id: job.id.clone(),
                error: message.clone(),
                error_kind: kind.clone(),
            };
            let mut admitted = manager.acquire_local_authority_pass().map_err(|()| {
                "creation failure commit rejected after fatal local authority closure".to_string()
            })?;
            let outcome = manager
                .db()
                .fail_conversation_creation_job(
                    &job.id,
                    &claim,
                    &message,
                    &kind,
                    phoenix_time::utc_now(),
                )
                .await
                .map_err(|e| e.to_string())?;
            if matches!(outcome, crate::db::CreationCasOutcome::ClaimLost) {
                tracing::debug!(job_id = %job.id, generation = claim.generation, "creation failure rejected after claim loss");
                return Ok(CreationDrainControl::Continue);
            }
            let broadcast_tx = manager.conversation_broadcaster(&conv_id).await;
            let _ = broadcast_tx
                .admitted_publication(&mut admitted)
                .state_change(
                    failed.clone(),
                    failed.presentation_mode().to_string(),
                    phoenix_time::utc_now(),
                );
            manager
                .evict_runtime(&conv_id, EvictionReason::CreationProvisioned)
                .await;
            Err(message)
        }
    }
}

fn creation_state_allows_existing_message_completion(state: &ConvState) -> bool {
    !matches!(
        state,
        ConvState::Provisioning { .. } | ConvState::LlmRequesting { .. }
    )
}

enum CreationProvisionError {
    Failed(String, ErrorKind),
    FatalAuthorityDeferred,
}

fn creation_admission_error(message: &str) -> CreationProvisionError {
    CreationProvisionError::Failed(message.to_string(), ErrorKind::Cancelled)
}

fn acquire_creation_admission(
    manager: &Arc<RuntimeManager>,
    message: &str,
) -> Result<crate::runtime::AdmittedOperation, CreationProvisionError> {
    manager
        .acquire_local_authority_pass()
        .map_err(|()| creation_admission_error(message))
}

impl From<(String, ErrorKind)> for CreationProvisionError {
    fn from(error: (String, ErrorKind)) -> Self {
        Self::Failed(error.0, error.1)
    }
}

enum ProvisionOutcome {
    SeededEmpty,
    InitialMessageSubmitted,
}

#[allow(clippy::too_many_lines)]
async fn provision_conversation(
    manager: &Arc<RuntimeManager>,
    job: &mut crate::db::ConversationCreationJob,
) -> Result<ProvisionOutcome, CreationProvisionError> {
    let intent = job.intent.clone();
    let CreationStatus::Claimed(claim) = job.protocol.status.clone() else {
        return Err((
            "creation provisioning lacks claim authority".to_string(),
            ErrorKind::ServerError,
        )
            .into());
    };
    let requested_mode = intent.mode.as_deref().unwrap_or("direct");
    if requested_mode != "direct" {
        return Err((
            format!(
                "Mode '{requested_mode}' was removed. Discard this and start a new conversation."
            ),
            ErrorKind::InvalidRequest,
        )
            .into());
    }
    let valid_cwd = crate::conversation_cwd::validate_conversation_cwd(&intent.cwd)
        .map_err(|e| (e.to_string(), ErrorKind::InvalidRequest))?;
    checkpoint_creation_stage(
        manager,
        job,
        &claim,
        phoenix_core::domain::creation_protocol::CreationStage::ResolveRepository,
    )
    .await?;
    let initial_cwd = valid_cwd.into_raw();
    let repo_root = phoenix_core::git::detect_git_repo_root(Path::new(&initial_cwd));

    let resolved_model = resolve_creation_model(&manager.llm_registry, intent.model.as_deref())
        .map_err(|error| (error, ErrorKind::InvalidRequest))?;

    let conv_mode = ConvMode::Direct;
    let effective_cwd = initial_cwd.clone();
    let mut project_id = None;
    let desired_base_branch = intent.base_branch.clone();

    if let Some(repo_root) = repo_root.clone() {
        let _admitted = acquire_creation_admission(
            manager,
            "creation project association rejected after fatal local authority closure",
        )?;
        match manager.db().find_or_create_project(&repo_root).await {
            Ok(project) => project_id = Some(project.id),
            Err(e) => {
                tracing::warn!(
                    conversation_id = %job.conversation_id,
                    repo_root,
                    error = %e,
                    "project association failed during async conversation creation; continuing without project"
                );
            }
        }
    }

    let files = manager
        .db()
        .get_conversation_creation_job_files(&job.id)
        .await
        .map_err(|e| (e.to_string(), ErrorKind::ServerError))?;
    let images = manager
        .db()
        .get_conversation_creation_job_images(&job.id)
        .await
        .map_err(|e| (e.to_string(), ErrorKind::ServerError))?;

    let name_baseline = manager
        .db()
        .capture_conversation_name_baseline(&job.conversation_id)
        .await
        .map_err(|e| (e.to_string(), ErrorKind::ServerError))?;
    let seed_title = intent.seed_label.clone().filter(|s| !s.trim().is_empty());
    let mut title_source = intent.text.trim().to_string();
    if !images.is_empty() {
        if !title_source.is_empty() {
            title_source.push('\n');
        }
        let _ = write!(
            title_source,
            "{} image attachment{}",
            images.len(),
            if images.len() == 1 { "" } else { "s" }
        );
    }
    if !files.is_empty() {
        if !title_source.is_empty() {
            title_source.push('\n');
        }
        let _ = write!(
            title_source,
            "{} file attachment{}",
            files.len(),
            if files.len() == 1 { "" } else { "s" }
        );
    }
    let generated_title = if seed_title.is_none() && !title_source.is_empty() {
        if let Some((cheap_model_id, cheap_model)) =
            manager.model_registry().get_cheap_model_with_id()
        {
            let effective_effort = manager
                .model_registry()
                .effective_effort(&cheap_model_id, None);
            crate::title_generator::generate_title(
                &title_source,
                cheap_model,
                effective_effort,
                manager.model_registry().output_token_limit(&cheap_model_id),
            )
            .await
        } else {
            None
        }
    } else {
        None
    };
    let title = seed_title
        .or(generated_title)
        .or_else(|| (!title_source.is_empty()).then_some(title_from_text(&title_source)));
    let slug = title
        .as_deref()
        .map(slugify_label)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(generate_slug);

    checkpoint_creation_stage(
        manager,
        job,
        &claim,
        phoenix_core::domain::creation_protocol::CreationStage::FinalizeAttachments,
    )
    .await?;
    let seeded_empty = (intent.seed_parent_id.is_some() || intent.seed_label.is_some())
        && intent.text.trim().is_empty()
        && images.is_empty()
        && files.is_empty();
    let expanded_initial_message = if seeded_empty {
        None
    } else {
        let expanded = if intent.expansion_preflighted {
            (
                intent.text.clone(),
                intent.llm_text.clone(),
                intent.skill_invocation.clone(),
            )
        } else {
            let resolution_root =
                crate::resolution_root::ResolutionRoot::working_dir(&effective_cwd);
            let expanded = crate::message_expander::expand(&intent.text, &resolution_root)
                .map_err(|e| {
                    (
                        format!("{} ({})", e, e.error_type()),
                        ErrorKind::InvalidRequest,
                    )
                })?;
            let llm_text =
                (expanded.llm_text != expanded.display_text).then_some(expanded.llm_text);
            (expanded.display_text, llm_text, expanded.skill_invocation)
        };
        checkpoint_creation_stage(
            manager,
            job,
            &claim,
            phoenix_core::domain::creation_protocol::CreationStage::ExpandInitialMessage,
        )
        .await?;
        Some(expanded)
    };
    let metadata_expected_stage = if seeded_empty {
        phoenix_core::domain::creation_protocol::CreationStage::FinalizeAttachments
    } else {
        phoenix_core::domain::creation_protocol::CreationStage::ExpandInitialMessage
    };

    if let Some(effort) = intent.effort {
        let route = intent
            .access_plan
            .as_deref()
            .and_then(|plan| phoenix_llm::AccessPlanName::parse(plan).ok())
            .map(|plan| phoenix_llm::RouteId::new(resolved_model.clone(), plan));
        let supported = match route.as_ref() {
            Some(route) => manager
                .llm_registry
                .supports_effort_for_route(route, effort),
            None => manager
                .llm_registry
                .supports_effort(&resolved_model, effort),
        };
        if !supported {
            return Err((
                format!("Effort '{effort}' is not supported by resolved model '{resolved_model}'"),
                ErrorKind::InvalidRequest,
            )
                .into());
        }
    }

    let mut metadata_admission = acquire_creation_admission(
        manager,
        "creation metadata publication rejected after fatal local authority closure",
    )?;
    if creation_metadata_needs_commit(job.protocol.stage) {
        let metadata_outcome = manager
            .db()
            .update_conversation_creation_metadata_and_mode(
                &job.id,
                &claim,
                &job.conversation_id,
                &name_baseline,
                &ConversationCreationMetadataUpdate {
                    slug: Some(slug.clone()),
                    title: Some(title.clone()),
                    cwd: Some(effective_cwd.clone()),
                    project_id: Some(project_id.clone()),
                    desired_base_branch: Some(desired_base_branch.clone()),
                },
                &conv_mode,
                &resolved_model,
                metadata_expected_stage,
                phoenix_core::domain::creation_protocol::CreationStage::CommitMetadata,
            )
            .await
            .map_err(|error| (error.to_string(), ErrorKind::ServerError))?;
        if matches!(metadata_outcome, crate::db::CreationCasOutcome::ClaimLost) {
            return Err((
                "creation claim was lost before metadata commit".to_string(),
                ErrorKind::Cancelled,
            )
                .into());
        }
        job.protocol.stage = phoenix_core::domain::creation_protocol::CreationStage::CommitMetadata;
    }
    let persisted_conversation = manager
        .db()
        .get_conversation(&job.conversation_id)
        .await
        .map_err(|e| (e.to_string(), ErrorKind::ServerError))?;
    let persisted_slug = persisted_conversation.slug.unwrap_or_else(|| slug.clone());
    let persisted_title = persisted_conversation.title.or_else(|| title.clone());

    if let Some(broadcast_tx) = {
        let runtimes = manager.runtimes.read().await;
        runtimes
            .get(&job.conversation_id)
            .map(|h| h.broadcast_tx.clone())
    } {
        let _ = broadcast_tx
            .admitted_publication(&mut metadata_admission)
            .event(|seq| SseEvent::ConversationUpdate {
                sequence_id: seq,
                update: ConversationMetadataUpdate {
                    slug: Some(persisted_slug.clone()),
                    title: persisted_title.clone(),
                    cwd: Some(effective_cwd.clone()),
                    project_id: persisted_conversation.project_id.clone(),
                    project_name: None,
                    updated_at: Some(persisted_conversation.updated_at.to_rfc3339()),
                    branch_name: conv_mode.branch_name().map(ToString::to_string),
                    worktree_path: conv_mode.worktree_path().map(ToString::to_string),
                    conv_mode_label: Some(conv_mode.label().to_string()),
                    base_branch: conv_mode.base_branch().map(ToString::to_string),
                    task_title: conv_mode.task_title().map(ToString::to_string),
                    work_scope_key: Some(
                        crate::work_scope::ResourceScopeKey::Work(
                            persisted_conversation
                                .attached_work_scope_id
                                .clone()
                                .expect("persisted conversation has work scope"),
                        )
                        .stable_key(),
                    ),
                    model: Some(resolved_model.clone()),
                    archived: Some(persisted_conversation.archived),
                    continued_in_conv_id: None,
                },
            });
    }

    if seeded_empty {
        let mut admitted = acquire_creation_admission(
            manager,
            "seeded creation completion rejected after fatal local authority closure",
        )?;
        let outcome = manager
            .db()
            .complete_seeded_empty_conversation_creation(
                &job.id,
                &claim,
                &job.conversation_id,
                phoenix_time::utc_now(),
            )
            .await
            .map_err(|e| (e.to_string(), ErrorKind::ServerError))?;
        if matches!(outcome, crate::db::CreationCasOutcome::ClaimLost) {
            return Err((
                "creation claim was lost before seeded completion".to_string(),
                ErrorKind::Cancelled,
            )
                .into());
        }
        if let Some(broadcast_tx) = {
            let runtimes = manager.runtimes.read().await;
            runtimes
                .get(&job.conversation_id)
                .map(|h| h.broadcast_tx.clone())
        } {
            let idle = ConvState::Idle;
            let _ = broadcast_tx
                .admitted_publication(&mut admitted)
                .state_change(
                    idle.clone(),
                    idle.presentation_mode().to_string(),
                    phoenix_time::utc_now(),
                );
        }
        manager
            .evict_runtime(&job.conversation_id, EvictionReason::CreationProvisioned)
            .await;
        return Ok(ProvisionOutcome::SeededEmpty);
    }

    let (display_text, llm_text, skill_invocation) = expanded_initial_message.ok_or_else(|| {
        (
            "initial message expansion was missing".to_string(),
            ErrorKind::ServerError,
        )
    })?;
    let message_id = job.message_id.clone().ok_or_else(|| {
        (
            "creation job missing initial message_id".to_string(),
            ErrorKind::ServerError,
        )
    })?;
    let event = Event::CreationProvisioned {
        job_id: job.id.clone(),
        claim: claim.clone(),
        initial_message: phoenix_core::domain::sm_event::SteerEntry {
            origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
            text: display_text,
            llm_text,
            images,
            files,
            message_id,
            user_agent: None,
            skill_invocation,
        },
    };
    manager
        .evict_runtime(&job.conversation_id, EvictionReason::CreationProvisioned)
        .await;
    let authority = renew_creation_claim_with_admission(manager, &job.id, &claim)
        .await
        .map_err(|error| (error, ErrorKind::ServerError))?;
    if matches!(authority, crate::db::CreationCasOutcome::ClaimLost) {
        return Err((
            "creation claim was lost before runtime bootstrap settlement".to_string(),
            ErrorKind::Cancelled,
        )
            .into());
    }
    let conversation_id = job.conversation_id.clone();
    let delivery = checkpoint_then_deliver_creation(
        || {
            checkpoint_creation_stage(
                manager,
                job,
                &claim,
                phoenix_core::domain::creation_protocol::CreationStage::Finalize,
            )
        },
        || manager.send_event(&conversation_id, event),
    )
    .await;
    classify_creation_delivery(delivery, manager.local_authority_is_closed())?;
    Ok(ProvisionOutcome::InitialMessageSubmitted)
}

pub(crate) struct RepositoryMutationLock {
    file: std::fs::File,
    lock_path: PathBuf,
}

impl RepositoryMutationLock {
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn common_directory(&self) -> Option<&Path> {
        self.lock_path.parent()
    }

    pub(crate) fn acquire(repo_root: &Path) -> Result<Self, (String, ErrorKind)> {
        Self::acquire_with_timeout(repo_root, Duration::from_secs(30))
    }

    fn acquire_with_timeout(
        repo_root: &Path,
        timeout: Duration,
    ) -> Result<Self, (String, ErrorKind)> {
        let deadline = phoenix_time::Instant::now() + timeout;
        let (file, lock_path) = Self::open_file(repo_root, timeout)?;
        Self::acquire_open_file_until(file, &lock_path, deadline)
    }

    fn acquire_open_file_until(
        file: std::fs::File,
        lock_path: &Path,
        deadline: phoenix_time::Instant,
    ) -> Result<Self, (String, ErrorKind)> {
        loop {
            if phoenix_time::Instant::now() >= deadline {
                return Err(Self::timed_out());
            }
            match file.try_lock_exclusive() {
                Ok(()) => {
                    let guard = Self {
                        file,
                        lock_path: lock_path.to_path_buf(),
                    };
                    if phoenix_time::Instant::now() >= deadline {
                        return Err(Self::timed_out());
                    }
                    return Ok(guard);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => {
                    return Err((
                        format!("could not lock repository {}: {error}", lock_path.display()),
                        ErrorKind::ServerError,
                    ));
                }
            }
            let remaining = deadline.saturating_duration_since(phoenix_time::Instant::now());
            if remaining.is_zero() {
                return Err(Self::timed_out());
            }
            phoenix_time::sleep_blocking(remaining.min(Duration::from_millis(25)));
        }
    }

    fn timed_out() -> (String, ErrorKind) {
        (
            "repository mutation lock acquisition timed out".to_string(),
            ErrorKind::ServerError,
        )
    }

    fn open_file(
        repo_root: &Path,
        timeout: Duration,
    ) -> Result<(std::fs::File, PathBuf), (String, ErrorKind)> {
        let common_dir = run_git_with_timeout(
            repo_root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            timeout,
        )
        .map_err(|error| (error, ErrorKind::ServerError))?;
        Self::open_common_directory_file(Path::new(common_dir.trim()))
    }

    fn open_common_directory_file(
        common_dir: &Path,
    ) -> Result<(std::fs::File, PathBuf), (String, ErrorKind)> {
        let lock_path = common_dir.join("phoenix-creation.lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|error| {
                (
                    format!(
                        "could not open repository creation lock {}: {error}",
                        lock_path.display()
                    ),
                    ErrorKind::ServerError,
                )
            })?;
        Ok((file, lock_path))
    }
}

impl Drop for RepositoryMutationLock {
    fn drop(&mut self) {
        if let Err(error) = self.file.unlock() {
            tracing::warn!(error = %error, "failed to unlock repository creation lock");
        }
    }
}

fn creation_metadata_needs_commit(
    stage: phoenix_core::domain::creation_protocol::CreationStage,
) -> bool {
    stage < phoenix_core::domain::creation_protocol::CreationStage::CommitMetadata
}

async fn checkpoint_then_deliver_creation<Checkpoint, CheckpointFuture, Deliver, DeliverFuture>(
    checkpoint: Checkpoint,
    deliver: Deliver,
) -> Result<(), (String, ErrorKind)>
where
    Checkpoint: FnOnce() -> CheckpointFuture,
    CheckpointFuture: std::future::Future<Output = Result<(), (String, ErrorKind)>>,
    Deliver: FnOnce() -> DeliverFuture,
    DeliverFuture: std::future::Future<Output = Result<(), String>>,
{
    checkpoint().await?;
    deliver().await.map_err(|error| {
        (
            format!("creation runtime event did not settle: {error}"),
            ErrorKind::ServerError,
        )
    })
}

fn classify_creation_delivery(
    delivery: Result<(), (String, ErrorKind)>,
    fatal_authority_closed: bool,
) -> Result<(), CreationProvisionError> {
    match delivery {
        Ok(()) => Ok(()),
        Err(_) if fatal_authority_closed => Err(CreationProvisionError::FatalAuthorityDeferred),
        Err(error) => Err(error.into()),
    }
}

async fn checkpoint_creation_stage(
    manager: &Arc<RuntimeManager>,
    job: &mut crate::db::ConversationCreationJob,
    claim: &phoenix_core::domain::creation_protocol::CreationClaim,
    target: phoenix_core::domain::creation_protocol::CreationStage,
) -> Result<(), (String, ErrorKind)> {
    while job.protocol.stage < target {
        let current = job.protocol.stage;
        let Some(next) = current.next() else {
            return Err((
                "creation stage cannot advance beyond finalize".to_string(),
                ErrorKind::ServerError,
            ));
        };
        let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
            (
                "creation stage commit rejected after fatal local authority closure".to_string(),
                ErrorKind::Cancelled,
            )
        })?;
        let outcome = manager
            .db()
            .advance_conversation_creation_stage(
                &job.id,
                claim,
                current,
                next,
                phoenix_time::utc_now(),
            )
            .await
            .map_err(|error| (error.to_string(), ErrorKind::ServerError))?;
        if matches!(outcome, crate::db::CreationCasOutcome::ClaimLost) {
            return Err((
                "creation claim was lost while checkpointing".to_string(),
                ErrorKind::Cancelled,
            ));
        }
        job.protocol.stage = next;
    }
    Ok(())
}

#[cfg(test)]
mod staging_diagnostic_tests {
    use super::*;

    #[test]
    fn ownership_conflicts_have_stable_specific_diagnostics() {
        assert_eq!(
            staging_ownership_conflict_diagnostic(StagingOwnershipConflict::OwnerMarkerMismatch),
            "product creation staging cleanup ownership conflict: owner marker does not match the durable ownership token"
        );
        assert_eq!(
            staging_ownership_conflict_diagnostic(
                StagingOwnershipConflict::ExistingOccupantNotProvablyOwned,
            ),
            "product creation staging cleanup ownership conflict: existing occupant is not provably owned by this creation"
        );
    }
}

#[cfg(test)]
mod temporary_creation_branch_tests {
    use super::*;

    #[test]
    fn managed_cleanup_deletes_only_implicit_temporary_branch() {
        let mut cleanup = test_cleanup_job();
        cleanup.intent.mode = Some("managed".to_string());
        cleanup.intent.checkout_ref = None;
        assert_eq!(
            temporary_creation_branch(&cleanup),
            Some("task-pending-conversa".to_string())
        );
        cleanup.intent.checkout_ref = Some("feature".to_string());
        assert_eq!(temporary_creation_branch(&cleanup), None);
        cleanup.intent.mode = Some("direct".to_string());
        cleanup.intent.checkout_ref = None;
        assert_eq!(temporary_creation_branch(&cleanup), None);
    }

    #[test]
    fn temporary_branch_is_deleted_after_worktree_cleanup() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_ops::run_git(repo.path(), &["init"]).unwrap();
        crate::git_ops::run_git(repo.path(), &["config", "user.email", "test@example.com"])
            .unwrap();
        crate::git_ops::run_git(repo.path(), &["config", "user.name", "Test"]).unwrap();
        std::fs::write(repo.path().join("README"), b"test").unwrap();
        crate::git_ops::run_git(repo.path(), &["add", "README"]).unwrap();
        crate::git_ops::run_git(repo.path(), &["commit", "-m", "initial"]).unwrap();
        crate::git_ops::run_git(repo.path(), &["branch", "task-pending-conversa"]).unwrap();

        delete_temporary_creation_branch(&repo.path().to_string_lossy(), "task-pending-conversa")
            .unwrap();
        assert!(crate::git_ops::run_git(
            repo.path(),
            &[
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/task-pending-conversa"
            ]
        )
        .is_err());
    }

    fn test_cleanup_job() -> crate::db::CreationCleanupJob {
        crate::db::CreationCleanupJob {
            job_id: "job".to_string(),
            conversation_id: "conversation-id".to_string(),
            intent: phoenix_core::domain::db_schema::ConversationCreationIntent {
                access_plan: None,
                cwd: "/tmp".to_string(),
                model: None,
                effort: None,
                text: String::new(),
                expansion_preflighted: false,
                llm_text: None,
                skill_invocation: None,
                message_id: String::new(),
                images: vec![],
                files: vec![],
                mode: None,
                base_branch: None,
                checkout_ref: None,
                seed_parent_id: None,
                seed_label: None,
                approved_task: None,
            },
            status: "cancelling".to_string(),
            generation: 1,
            worker_id: "worker".to_string(),
            token: "token".to_string(),
            lease_until: phoenix_time::utc_now(),
            reservations: vec![],
        }
    }
}

#[cfg(test)]
mod product_creation_delivery_replay_tests {
    use super::*;
    use crate::db::{
        Database, ProductCreationGitPublicationFacts, ProductCreationIntent,
        ProductCreationPublishInput,
    };
    use crate::platform::PlatformCapability;
    use crate::runtime::RuntimeManager;
    use crate::tools::mcp::McpClientManager;
    use phoenix_core::domain::db_schema::Conversation;
    use phoenix_core::domain::llm_types::ServiceTier;
    use phoenix_core::llm_language::LlmLanguage;
    use phoenix_core::work_scope::WorkScopeId;
    use phoenix_core::work_scope::{AuthorityKind, EnvironmentContext, RuntimeRole};
    use phoenix_llm::ModelRegistry;

    #[allow(clippy::too_many_lines)]
    async fn assert_private_composed_workspace(
        db: &Database,
        claimed: &crate::db::ClaimedProductCreationJob,
        plan: &crate::db::ProjectWorkspacePlan,
    ) {
        let workspace = Path::new(plan.owned_workspace_path.as_deref().unwrap());
        let metadata = std::fs::symlink_metadata(workspace).unwrap();
        assert!(metadata.file_type().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        }
        let identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(workspace).unwrap();
        let parent = workspace.parent().unwrap();
        let parent_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(parent).unwrap();
        let authority = db
            .establish_project_composition_authority(
                &claimed.job.request_id,
                &claimed.job.product_conversation_id,
                &claimed.claim,
                plan,
                "assertion-only-token",
                &parent_identity,
            )
            .await
            .unwrap();
        let stage_identity = db
            .project_composition_stage_identity(&claimed.job.request_id, &claimed.claim, &authority)
            .await
            .unwrap()
            .expect("installed workspace has a persisted stage identity");
        assert_eq!(identity, stage_identity);
        let marker = workspace.join(".phoenix-owner");
        assert!(std::fs::symlink_metadata(&marker)
            .unwrap()
            .file_type()
            .is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&marker).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            format!(
                "{}\n{}\n{}\n{}\n",
                authority.request_id,
                authority.product_conversation_id,
                authority.plan_fingerprint,
                authority.ownership_token,
            )
        );
        let mut entries = std::fs::read_dir(workspace)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        entries.sort();
        let mut expected_entries = vec![std::ffi::OsString::from(".phoenix-owner")];
        expected_entries.extend(
            (0..plan.roots.len())
                .map(|ordinal| std::ffi::OsString::from(format!("root-{ordinal}"))),
        );
        expected_entries.sort();
        assert_eq!(entries, expected_entries);

        let authority = db
            .claimed_project_composition_authority(&claimed.job.request_id, &claimed.claim)
            .await
            .unwrap()
            .expect("installed workspace has a persisted composition authority");
        let batch = db
            .project_composition_link_receipts(
                &claimed.job.request_id,
                &claimed.claim,
                &authority,
                &stage_identity,
            )
            .await
            .unwrap();
        assert!(
            batch.is_complete(),
            "every composed root has a durable receipt"
        );
        assert_eq!(batch.receipts().len(), plan.roots.len());
        for (ordinal, root) in plan.roots.iter().enumerate() {
            let path = Path::new(&root.exposure_path);
            let expected = workspace.join(format!("root-{ordinal}"));
            assert_eq!(path, expected);
            let link = std::fs::symlink_metadata(path).unwrap();
            assert!(
                link.file_type().is_symlink(),
                "root exposure must be a symlink"
            );
            let receipt = &batch.receipts()[ordinal];
            let target =
                root.managed_checkout_path
                    .as_deref()
                    .unwrap_or_else(|| match &root.intent {
                        crate::db::ProjectRootIntent::ManagedGit { resolved, .. }
                        | crate::db::ProjectRootIntent::SharedGit { resolved, .. }
                        | crate::db::ProjectRootIntent::SharedDirectory { resolved, .. } => {
                            resolved
                        }
                    });
            assert_eq!(
                receipt.ordinal,
                i64::try_from(ordinal).expect("root count fits in an i64 receipt ordinal")
            );
            assert_eq!(receipt.entry_path, format!("root-{ordinal}"));
            assert_eq!(receipt.target_path, target);
            assert_eq!(std::fs::read_link(path).unwrap(), Path::new(target));
        }
        super::super::project_workspace_composition::validate_project_composition_link_inventory(
            &authority,
            parent,
            &stage_identity,
            batch.receipts(),
        )
        .expect("installed links match their exact durable receipts");
        assert!(plan.roots.iter().all(|root| {
            root.managed_checkout_path.as_deref().is_none_or(|path| {
                Path::new(path) != workspace && !Path::new(path).starts_with(workspace)
            })
        }));
    }

    async fn create_test_composition_links(
        db: &Database,
        claimed: &crate::db::ClaimedProductCreationJob,
        plan: &crate::db::ProjectWorkspacePlan,
        readiness: &CompleteProjectReadiness,
        authority: &crate::db::ProjectCompositionAuthority,
        stage_identity: &crate::db::project_root_capture::DirectoryIdentity,
    ) -> Vec<crate::db::ProjectCompositionLinkReceipt> {
        let entries = project_composition_link_entries(plan, readiness).unwrap();
        let parent = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap())
            .parent()
            .unwrap()
            .to_path_buf();
        let existing = db
            .project_composition_link_receipts(
                &claimed.job.request_id,
                &claimed.claim,
                authority,
                stage_identity,
            )
            .await
            .unwrap()
            .receipts()
            .to_vec();
        let link_db = db.clone();
        let request_id = claimed.job.request_id.clone();
        let claim = claimed.claim.clone();
        let link_authority = authority.clone();
        let link_stage_identity = stage_identity.clone();
        let entry_prefix = std::cell::RefCell::new(existing.clone());
        tokio::task::spawn_blocking(move || {
            let handle = tokio::runtime::Handle::current();
            super::super::project_workspace_composition::create_project_composition_links_without_lock(
                &link_authority,
                &parent,
                &link_stage_identity,
                &entries,
                &existing,
                |ordinal| {
                    let permit = handle
                        .block_on(link_db.admit_project_composition_link_creation(
                            &request_id,
                            &claim,
                            &link_authority,
                            &link_stage_identity,
                            entry_prefix.borrow().as_slice(),
                            ordinal,
                            &entries[ordinal].0,
                            &entries[ordinal].1,
                        ))
                        .map_err(|error| error.to_string())?;
                    Ok(permit)
                },
                |permit, receipt| {
                    handle
                        .block_on(link_db.record_project_composition_link_receipt(
                            &request_id,
                            &link_authority,
                            &link_stage_identity,
                            permit,
                            receipt,
                        ))
                        .map_err(|error| error.to_string())?;
                    entry_prefix.borrow_mut().push(receipt.clone());
                    Ok(())
                },
            )
        })
        .await
        .unwrap()
        .unwrap();
        db.project_composition_link_receipts(
            &claimed.job.request_id,
            &claimed.claim,
            authority,
            stage_identity,
        )
        .await
        .unwrap()
        .into_complete()
        .unwrap()
    }

    fn stale_delivery_conversation(
        conversation_id: &str,
        product_conversation_id: &phoenix_core::domain::close::ProductConversationId,
        cwd: &str,
    ) -> Conversation {
        Conversation {
            id: conversation_id.to_string(),
            product_conversation_id: product_conversation_id.clone(),
            slug: Some(conversation_id.to_string()),
            title: Some(conversation_id.to_string()),
            cwd: cwd.to_string(),
            parent_conversation_id: None,
            user_initiated: true,
            state: ConvState::Idle,
            state_updated_at: phoenix_time::utc_now(),
            created_at: phoenix_time::utc_now(),
            updated_at: phoenix_time::utc_now(),
            archived: true,
            model: None,
            effort: None,
            service_tier: ServiceTier::Standard,
            project_id: None,
            conv_mode: ConvMode::Direct,
            runtime_role: RuntimeRole::User,
            attached_work_scope_id: Some(WorkScopeId::new()),
            desired_base_branch: None,
            message_count: 0,
            transcript_generation: 1,
            seed_parent_id: None,
            seed_label: None,
            continued_in_conv_id: None,

            llm_language: LlmLanguage::Caveman,
            spawned_from_conversation_id: None,
        }
    }
    fn test_runtime_manager(db: Database) -> Arc<RuntimeManager> {
        Arc::new(RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::new_empty()),
            PlatformCapability::None {
                details: "test".to_string(),
            },
            Arc::new(McpClientManager::new()),
            None,
        ))
    }

    async fn stop_test_creation_worker(manager: Arc<RuntimeManager>) {
        let stopped = Arc::downgrade(&manager);
        manager.signal_fatal_local_authority("test_creation_scheduler_shutdown");
        drop(manager);
        phoenix_time::timer::timeout(Duration::from_secs(5), async {
            while stopped.strong_count() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("creation worker must release its runtime manager before test teardown");
    }

    async fn advance_product_metadata_for_test(
        db: &Database,
        claimed: &crate::db::ClaimedProductCreationJob,
    ) {
        use phoenix_db::ProductCreationProvisioningStage as Stage;
        for stage in [
            Stage::ResolveRepository,
            Stage::ResolveStartingPin,
            Stage::MaterializeWorktree,
            Stage::FinalizeAttachments,
            Stage::CommitMetadata,
        ] {
            assert!(db
                .advance_product_creation_provisioning_stage(
                    &claimed.job.request_id,
                    &claimed.claim,
                    stage,
                )
                .await
                .unwrap());
        }
    }

    async fn product_creation_job(
        db: &Database,
        request_id: &str,
    ) -> crate::db::ProductCreationJobRecord {
        db.get_product_creation_job(request_id)
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn retry_checkpoints_skip_completed_phases_without_regressing_durable_stage() {
        use phoenix_db::ProductCreationProvisioningStage as Stage;
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        db.accept_product_creation(
            "later-stage",
            &ProductCreationIntent {
                access_plan: None,
                origin: phoenix_db::ProductCreationOrigin::UserApi,
                cwd: "/tmp/later-stage".to_string(),
                objective: "inspect".to_string(),
                model: None,
                effort: None,
                llm_language: LlmLanguage::Caveman,
                images: Vec::new(),
                workspace: crate::db::ProductCreationWorkspace::default(),
            },
        )
        .await
        .unwrap();
        let claimed = db
            .claim_product_creation(
                "later-stage",
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        for stage in [
            Stage::ResolveRepository,
            Stage::ResolveStartingPin,
            Stage::MaterializeWorktree,
            Stage::FinalizeAttachments,
        ] {
            assert!(db
                .advance_product_creation_provisioning_stage("later-stage", &claimed.claim, stage)
                .await
                .unwrap());
        }
        assert!(db
            .schedule_product_creation_retry(
                "later-stage",
                &claimed.claim,
                "retry",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        let retry = product_creation_job(&db, "later-stage").await;
        let claimed = db
            .claim_product_creation(
                "later-stage",
                "replacement",
                "replacement-token",
                retry.retry_at.unwrap(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let mut current_stage = claimed.job.provisioning_stage;
        let before = claimed.job.clone();
        for stage in [
            Stage::ValidateIntent,
            Stage::ResolveRepository,
            Stage::ResolveStartingPin,
            Stage::MaterializeWorktree,
            Stage::FinalizeAttachments,
        ] {
            checkpoint_product_creation_stage(&manager, &claimed, &mut current_stage, stage)
                .await
                .unwrap();
            assert_eq!(current_stage, Stage::FinalizeAttachments);
            assert_eq!(product_creation_job(&db, "later-stage").await, before);
        }
        checkpoint_product_creation_stage(
            &manager,
            &claimed,
            &mut current_stage,
            Stage::CommitMetadata,
        )
        .await
        .unwrap();
        assert_eq!(current_stage, Stage::CommitMetadata);
        let advanced = product_creation_job(&db, "later-stage").await;
        assert_eq!(advanced.provisioning_stage, Stage::CommitMetadata);
        assert!(advanced.stage_updated_at >= before.stage_updated_at);
    }

    async fn accept_and_claim_product_at(
        db: &Database,
        request_id: &str,
        cwd: &Path,
    ) -> crate::db::ClaimedProductCreationJob {
        db.accept_product_creation(
            request_id,
            &ProductCreationIntent {
                access_plan: None,
                origin: phoenix_db::ProductCreationOrigin::UserApi,
                cwd: cwd.to_string_lossy().into_owned(),
                objective: "inspect".to_string(),
                model: None,
                effort: None,
                llm_language: LlmLanguage::Caveman,
                images: Vec::new(),
                workspace: crate::db::ProductCreationWorkspace::default(),
            },
        )
        .await
        .unwrap();
        db.claim_product_creation(
            request_id,
            "worker",
            "token",
            phoenix_time::utc_now(),
            chrono::Duration::seconds(30),
        )
        .await
        .unwrap()
        .unwrap()
    }

    #[tokio::test]
    async fn skipped_retry_checkpoint_rejects_replaced_and_cancelled_claims() {
        use phoenix_db::ProductCreationProvisioningStage as Stage;
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        let mut old = accept_and_claim_product_at(&db, "skipped-fence", Path::new("/tmp")).await;
        advance_product_metadata_for_test(&db, &old).await;
        old.job = db
            .get_product_creation_job("skipped-fence")
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .schedule_product_creation_retry(
                "skipped-fence",
                &old.claim,
                "retry",
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        let retry = db
            .get_product_creation_job("skipped-fence")
            .await
            .unwrap()
            .unwrap();
        let replacement = db
            .claim_product_creation(
                "skipped-fence",
                "replacement",
                "new-token",
                retry.retry_at.unwrap(),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        let mut stage = old.job.provisioning_stage;
        assert!(checkpoint_product_creation_stage(
            &manager,
            &old,
            &mut stage,
            Stage::ResolveStartingPin,
        )
        .await
        .is_err());
        assert_eq!(stage, Stage::CommitMetadata);
        assert_eq!(
            db.get_product_creation_job("skipped-fence")
                .await
                .unwrap()
                .unwrap(),
            replacement.job
        );

        assert!(db
            .cancel_product_creation("skipped-fence", phoenix_time::utc_now())
            .await
            .unwrap());
        let cancelled = db
            .get_product_creation_job("skipped-fence")
            .await
            .unwrap()
            .unwrap();
        let mut stage = replacement.job.provisioning_stage;
        assert!(checkpoint_product_creation_stage(
            &manager,
            &replacement,
            &mut stage,
            Stage::ValidateIntent,
        )
        .await
        .is_err());
        assert_eq!(
            db.get_product_creation_job("skipped-fence")
                .await
                .unwrap()
                .unwrap(),
            cancelled
        );
    }

    fn initialized_product_repository() -> (tempfile::TempDir, std::path::PathBuf) {
        initialized_product_repository_in(None)
    }

    fn initialized_product_repository_in(
        parent: Option<&Path>,
    ) -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = match parent {
            Some(parent) => tempfile::tempdir_in(parent).unwrap(),
            None => tempfile::tempdir().unwrap(),
        };
        let repo = directory.path().canonicalize().unwrap();
        for args in [
            vec!["init", "--initial-branch=main"],
            vec!["config", "user.name", "Product Creation Test"],
            vec!["config", "user.email", "product-creation@example.invalid"],
            vec![
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "main pin",
            ],
            vec!["tag", "protected-tag"],
            vec!["checkout", "-b", "user-work"],
            vec![
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "user work",
            ],
        ] {
            crate::git_ops::run_git(repo.as_path(), &args).unwrap();
        }
        (directory, repo)
    }

    fn product_repository_refs(repo: &Path) -> String {
        crate::git_ops::run_git(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
                "refs/tags",
            ],
        )
        .unwrap()
    }

    #[tokio::test]
    async fn product_worker_materializes_persisted_pin_detached_without_changing_refs() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        let mut claimed = accept_and_claim_product_at(&db, "git-pin", repo.as_path()).await;
        let (oid, base) = strict_product_creation_pin(repo.as_path()).unwrap();
        assert_eq!(base, "main");
        assert_ne!(
            crate::git_ops::run_git(repo.as_path(), &["rev-parse", "HEAD"])
                .unwrap()
                .trim(),
            oid
        );
        assert!(matches!(
            db.pin_product_creation_once("git-pin", &claimed.claim, &oid, &base, "fresh")
                .await
                .unwrap(),
            crate::db::ProductCreationPinOutcome::Pinned(_)
        ));
        claimed.job = db
            .get_product_creation_job("git-pin")
            .await
            .unwrap()
            .unwrap();
        let persisted_oid = claimed.job.pin_exact_checkout_oid.clone().unwrap();
        assert_eq!(persisted_oid, oid);
        // Move main after pin persistence so re-resolving the branch cannot pass this test.
        crate::git_ops::run_git(repo.as_path(), &["update-ref", "refs/heads/main", "HEAD"])
            .unwrap();
        let before = product_repository_refs(repo.as_path());
        assert_eq!(
            before.lines().count(),
            3,
            "snapshot must include both heads and the tag"
        );
        assert!(before.contains("refs/heads/main "));
        assert!(before.contains("refs/heads/user-work "));
        assert!(before.contains("refs/tags/protected-tag "));
        let original_head =
            crate::git_ops::run_git(repo.as_path(), &["rev-parse", "HEAD"]).unwrap();
        assert_ne!(original_head.trim(), persisted_oid);
        let worktree = deterministic_worktree_path(
            repo.as_path().to_str().unwrap(),
            claimed.job.product_conversation_id.as_str(),
        );
        let result = Box::pin(process_product_creation_until_closed(&manager, claimed)).await;
        let job = db
            .get_product_creation_job("git-pin")
            .await
            .unwrap()
            .unwrap();
        assert!(job.published_conversation_id.is_some(), "{result:?}");
        assert_eq!(job.pin_exact_checkout_oid.as_deref(), Some(oid.as_str()));
        validate_detached_worktree(&worktree, &persisted_oid).unwrap();
        assert_eq!(
            crate::git_ops::run_git(&worktree, &["rev-parse", "HEAD"])
                .unwrap()
                .trim(),
            persisted_oid
        );
        assert!(crate::git_ops::run_git(&worktree, &["symbolic-ref", "-q", "HEAD"]).is_err());
        assert_eq!(product_repository_refs(repo.as_path()), before);
        assert_eq!(
            crate::git_ops::run_git(repo.as_path(), &["rev-parse", "HEAD"]).unwrap(),
            original_head
        );
        assert_eq!(
            crate::git_ops::run_git(repo.as_path(), &["symbolic-ref", "HEAD"])
                .unwrap()
                .trim(),
            "refs/heads/user-work"
        );
    }

    #[tokio::test]
    async fn cancellation_while_waiting_for_repository_lock_fences_late_pin_and_stage() {
        use phoenix_db::ProductCreationProvisioningStage as Stage;
        let (_directory, repo) = initialized_product_repository();
        let before_refs = product_repository_refs(repo.as_path());
        let lock = RepositoryMutationLock::acquire(repo.as_path()).unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        let claimed = accept_and_claim_product_at(&db, "cancel-lock", repo.as_path()).await;
        let worktree = deterministic_worktree_path(
            repo.as_path().to_str().unwrap(),
            claimed.job.product_conversation_id.as_str(),
        );
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            let claimed = claimed.clone();
            async move { Box::pin(process_product_creation_until_closed(&manager, claimed)).await }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), async {
            loop {
                let job = db
                    .get_product_creation_job("cancel-lock")
                    .await
                    .unwrap()
                    .unwrap();
                if job.provisioning_stage == Stage::ResolveStartingPin {
                    break;
                }
                assert!(
                    !worker.is_finished(),
                    "worker exited before the pin lock barrier"
                );
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(!worker.is_finished());
        assert!(db
            .cancel_product_creation("cancel-lock", phoenix_time::utc_now())
            .await
            .unwrap());
        let cancelled = db
            .get_product_creation_job("cancel-lock")
            .await
            .unwrap()
            .unwrap();
        assert!(cancelled.claim_generation > claimed.claim.generation);
        drop(lock);
        assert!(phoenix_time::timer::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        assert_eq!(
            db.get_product_creation_job("cancel-lock")
                .await
                .unwrap()
                .unwrap(),
            cancelled
        );
        assert_eq!(cancelled.provisioning_stage, Stage::ResolveStartingPin);
        assert!(cancelled.pin_exact_checkout_oid.is_none());
        assert!(cancelled.staging_path.is_none());
        assert!(cancelled.published_conversation_id.is_none());
        assert!(cancelled.published_product_id.is_none());
        assert!(db
            .get_product_creation_resource_reservations("cancel-lock")
            .await
            .unwrap()
            .is_empty());
        assert!(!worktree.exists());
        assert_eq!(product_repository_refs(repo.as_path()), before_refs);
        let mut stage = Stage::ResolveStartingPin;
        assert!(checkpoint_product_creation_stage(
            &manager,
            &claimed,
            &mut stage,
            Stage::MaterializeWorktree,
        )
        .await
        .is_err());
        assert_eq!(
            db.get_product_creation_job("cancel-lock")
                .await
                .unwrap()
                .unwrap(),
            cancelled
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn project_observation_rejects_unregistered_matching_checkout() {
        let (_temp, repo) = initialized_product_repository();
        let repo = std::fs::canonicalize(repo).unwrap();
        let oid = crate::git_ops::run_git(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();
        let destination = deterministic_worktree_path(repo.to_str().unwrap(), "observation-test");
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        let reservation = crate::db::ProductCreationResourceReservation {
            id: "reservation".into(),
            request_id: "request".into(),
            generation: 1,
            repository_identity: repo.to_str().unwrap().into(),
            resource_identity: destination.to_str().unwrap().into(),
            status: "reserved".into(),
            ownership_token: Some("owner".into()),
        };
        crate::git_ops::run_git_for_test(
            &repo,
            &[
                "clone",
                "--quiet",
                repo.to_str().unwrap(),
                destination.to_str().unwrap(),
            ],
        )
        .unwrap();
        crate::git_ops::run_git_for_test(&destination, &["checkout", "--detach", "--quiet", &oid])
            .unwrap();
        write_product_creation_owner_marker(&destination, "owner").unwrap();
        let lock = RepositoryMutationLock::acquire(&repo).unwrap();
        assert!(observe_registered_project_worktree(
            &lock,
            &ProjectWorktreeObservationInput {
                reservation: &reservation,
                request_id: "request",
                ordinal: 0,
                generation: 1,
            },
            &repo,
            &destination,
            &oid
        )
        .is_err());
        std::fs::remove_dir_all(&destination).unwrap();
        crate::git_ops::run_git_for_test(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                destination.to_str().unwrap(),
                &oid,
            ],
        )
        .unwrap();
        write_product_creation_owner_marker(&destination, "owner").unwrap();
        assert!(observe_registered_project_worktree(
            &lock,
            &ProjectWorktreeObservationInput {
                reservation: &reservation,
                request_id: "request",
                ordinal: 0,
                generation: 1,
            },
            &repo,
            &destination,
            &oid
        )
        .is_ok());
        let target = crate::db::ProjectManagedRetirementTarget {
            registration: Some(test_registration_witness(&repo, &destination)),
            repository: repo.to_string_lossy().into_owned(),
            destination: destination.to_string_lossy().into_owned(),
            oid: oid.clone(),
            token: "owner".into(),
            identity: crate::db::project_root_capture::DirectoryIdentity::observe(&destination)
                .unwrap(),
        };
        assert!(validate_project_managed_retirement_target(&lock, &target).is_ok());
        let legacy = ProjectManagedRetirementTarget {
            registration: None,
            ..target.clone()
        };
        assert!(validate_project_managed_retirement_target(&lock, &legacy).is_err());
        let registration = target.registration.as_ref().unwrap();
        let mut wrong_registration_identity = registration.identity().clone();
        wrong_registration_identity.file.push('x');
        let wrong_registration = ProjectManagedRetirementTarget {
            registration: Some(
                ProjectManagedRegistrationWitness::new(
                    registration.admin_name().into(),
                    wrong_registration_identity,
                )
                .unwrap(),
            ),
            ..target.clone()
        };
        assert!(validate_project_managed_retirement_target(&lock, &wrong_registration).is_err());
        let wrong_owner = crate::db::ProjectManagedRetirementTarget {
            token: "not-owner".into(),
            ..target
        };
        assert!(validate_project_managed_retirement_target(&lock, &wrong_owner).is_err());
    }

    fn test_registration_witness(
        repo: &Path,
        destination: &Path,
    ) -> ProjectManagedRegistrationWitness {
        let common =
            std::fs::canonicalize(git_common_dir_for_repository_root(repo).unwrap()).unwrap();
        observe_project_managed_registration(&common, destination).unwrap()
    }

    struct InternalProjectAcceptanceState {
        _repository_dir: tempfile::TempDir,
        _runtime_home: tempfile::TempDir,
        _database_dir: Option<tempfile::TempDir>,
        temp: tempfile::TempDir,
        db: Database,
        manager: Arc<RuntimeManager>,
        first: PathBuf,
        second: PathBuf,
        intent: ProductCreationIntent,
        claimed: crate::db::ClaimedProductCreationJob,
    }

    impl InternalProjectAcceptanceState {
        async fn setup() -> Self {
            Self::setup_with_options(false, true, false).await
        }

        async fn setup_all_shared() -> Self {
            Self::setup_with_options(true, true, false).await
        }

        async fn setup_without_parent() -> Self {
            Self::setup_with_options(false, false, false).await
        }

        async fn setup_single_root_without_parent() -> Self {
            Self::setup_with_options(true, false, true).await
        }

        async fn setup_with_options(
            all_shared: bool,
            initialize_parent: bool,
            single_root: bool,
        ) -> Self {
            Self::setup_with_database(
                all_shared,
                initialize_parent,
                single_root,
                Database::open_in_memory().await.unwrap(),
                None,
            )
            .await
        }

        async fn setup_for_mixed_publication() -> Self {
            let database_dir = tempfile::tempdir().unwrap();
            let database_path = database_dir.path().join("mixed-publication.sqlite");
            let db = Database::open_migrated_for_test(database_path.to_str().unwrap())
                .await
                .expect("test-support entrance opens a migrated file-backed database");
            Self::setup_with_database(false, true, false, db, Some(database_dir)).await
        }

        #[allow(clippy::too_many_lines)]
        async fn setup_with_database(
            all_shared: bool,
            initialize_parent: bool,
            single_root: bool,
            db: Database,
            database_dir: Option<tempfile::TempDir>,
        ) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let runtime_home = tempfile::tempdir_in(temp.path()).unwrap();
            let runtime_env = phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(
                runtime_home.path(),
            );
            let retriever = Arc::new(db.fts_retriever());
            let manager = Arc::new(RuntimeManager::new_with_message_retriever_and_runtime_env(
                db.clone(),
                Arc::new(ModelRegistry::new_empty()),
                retriever,
                PlatformCapability::None {
                    details: "test".to_string(),
                },
                Arc::new(McpClientManager::new()),
                None,
                &runtime_env,
            ));
            if initialize_parent {
                super::super::project_composition_parent::initialize(&db, runtime_home.path())
                    .await
                    .expect("test fixture independently bootstraps the owned composition parent");
            }
            let (repository_dir, repository_first) =
                initialized_product_repository_in(Some(temp.path()));
            let first = if all_shared {
                let path = temp.path().join("shared-first");
                std::fs::create_dir(&path).unwrap();
                path
            } else {
                repository_first
            };
            let second = temp.path().join("shared");
            std::fs::create_dir(&second).unwrap();
            std::fs::write(second.join("keep"), b"shared original").unwrap();
            let mut roots = vec![crate::db::ProjectBlueprintRoot {
                kind: if all_shared {
                    crate::db::ProjectRootKind::Directory
                } else {
                    crate::db::ProjectRootKind::GitCheckout
                },
                location: first.to_str().unwrap().to_owned(),
            }];
            if !single_root {
                roots.push(crate::db::ProjectBlueprintRoot {
                    kind: crate::db::ProjectRootKind::Directory,
                    location: second.to_str().unwrap().to_owned(),
                });
            }
            db.put_project_blueprint("worker-project", "Project", &roots)
                .await
                .unwrap();
            let intent = ProductCreationIntent {
                access_plan: None,
                origin: phoenix_db::ProductCreationOrigin::UserApi,
                cwd: first.to_str().unwrap().to_owned(),
                objective: "Please inspect the composed workspace and report its contents."
                    .to_owned(),
                model: None,
                effort: None,
                llm_language: LlmLanguage::Caveman,
                images: Vec::new(),
                workspace: crate::db::ProductCreationWorkspace::default(),
            };
            crate::conversation_actions::accept_project_creation(
                &db,
                "worker-project-request",
                "worker-project",
                &intent,
            )
            .await
            .unwrap();
            let claimed = db
                .claim_product_creation(
                    "worker-project-request",
                    "worker",
                    "token",
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            Self {
                _repository_dir: repository_dir,
                _runtime_home: runtime_home,
                _database_dir: database_dir,
                temp,
                db,
                manager,
                first,
                second,
                intent,
                claimed,
            }
        }

        async fn create_legacy_composition_plan(
            &self,
        ) -> (
            crate::db::AcceptedProjectWorkspace,
            crate::db::ProjectWorkspacePlan,
            PathBuf,
        ) {
            let workspace = self
                .db
                .claimed_project_workspace(&self.claimed.job.request_id, &self.claimed.claim)
                .await
                .unwrap()
                .unwrap();
            let legacy_parent = self.manager.runtime_home().join("owned-project-workspaces");
            std::fs::create_dir(&legacy_parent).unwrap();
            let plan = self
                .db
                .load_or_create_project_workspace_plan(
                    &self.claimed.job.request_id,
                    &self.claimed.claim,
                    |capture, reserved| {
                        let mut paths = propose_project_workspace_paths_under(
                            capture,
                            self.claimed.job.product_conversation_id.as_str(),
                            reserved,
                            Some(self.manager.runtime_home()),
                        )
                        .map_err(crate::db::DbError::ProductCreationIntentInvalid)?;
                        let destination = legacy_parent.join(format!(
                            "{}-workspace",
                            self.claimed.job.product_conversation_id
                        ));
                        paths.composed_workspace_path =
                            Some(destination.to_string_lossy().into_owned());
                        for root in &mut paths.roots {
                            root.exposure_path = Some(
                                destination
                                    .join(format!("root-{}", root.ordinal))
                                    .to_string_lossy()
                                    .into_owned(),
                            );
                        }
                        Ok(paths)
                    },
                )
                .await
                .unwrap();
            (workspace, plan, legacy_parent)
        }

        async fn verify_publication_and_preflight_fences(&self) {
            let Self { db, intent, .. } = self;
            crate::conversation_actions::accept_project_creation(
                db,
                "publication-fence",
                "worker-project",
                intent,
            )
            .await
            .unwrap();
            let publication_claim = db
                .claim_product_creation(
                    "publication-fence",
                    "worker",
                    "publication-token",
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            advance_product_metadata_for_test(db, &publication_claim).await;
            let conversation = stale_delivery_conversation(
                "blocked-project-conversation",
                &publication_claim.job.product_conversation_id,
                &intent.cwd,
            );
            assert!(!db
                .publish_product_creation_atomically(&ProductCreationPublishInput {
                    request_id: "publication-fence".into(),
                    claim: publication_claim.claim,
                    conversation,
                    authority_kind: AuthorityKind::Direct,
                    environment: EnvironmentContext::UnownedCwd {
                        cwd: intent.cwd.clone()
                    },
                    git_publication: None,
                })
                .await
                .unwrap());
            let blocked = db
                .get_product_creation_job("publication-fence")
                .await
                .unwrap()
                .unwrap();
            assert!(
                blocked.published_product_id.is_none()
                    && blocked.published_conversation_id.is_none()
            );
            self.verify_preflight_fences().await;
        }

        async fn verify_preflight_fences(&self) {
            let Self {
                temp,
                db,
                manager,
                first,
                second,
                intent,
                ..
            } = self;
            // A later missing or replaced shared root must prevent the first managed effect.
            for (request, replace) in [("preflight-missing", false), ("preflight-replaced", true)] {
                crate::conversation_actions::accept_project_creation(
                    db,
                    request,
                    "worker-project",
                    intent,
                )
                .await
                .unwrap();
                let preflight_claim = db
                    .claim_product_creation(
                        request,
                        "preflight",
                        "preflight-claim",
                        phoenix_time::utc_now(),
                        chrono::Duration::minutes(5),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                let expected_path = deterministic_worktree_path(
                    std::fs::canonicalize(first).unwrap().to_str().unwrap(),
                    &format!("{}-root-0", preflight_claim.job.product_conversation_id),
                );
                let original = temp.path().join(format!("{request}-original"));
                std::fs::rename(second, &original).unwrap();
                if replace {
                    std::fs::create_dir(second).unwrap();
                }
                let accepted = db
                    .claimed_project_workspace(request, &preflight_claim.claim)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    observe_complete_project_readiness(manager, &preflight_claim, accepted)
                        .await
                        .is_err()
                );
                assert!(process_claimed_product_creation(manager, &preflight_claim)
                    .await
                    .is_err());
                assert!(!expected_path.exists());
                assert!(db
                    .get_product_creation_resource_reservations(request)
                    .await
                    .unwrap()
                    .is_empty());
                assert!(db
                    .claimed_project_root_pin(request, &preflight_claim.claim, 0)
                    .await
                    .unwrap()
                    .is_none());
                let job = db.get_product_creation_job(request).await.unwrap().unwrap();
                assert!(
                    job.published_product_id.is_none() && job.published_conversation_id.is_none()
                );
                if replace {
                    std::fs::remove_dir(second).unwrap();
                }
                std::fs::rename(&original, second).unwrap();
            }
        }

        async fn verify_claim_takeover_fences(&self) {
            for witnessed in [false, true] {
                let (request, destination, successor_time, successor) =
                    self.prepare_claim_takeover_case(witnessed).await;
                self.verify_claim_takeover_outcome(
                    witnessed,
                    request,
                    &destination,
                    successor_time,
                    &successor,
                )
                .await;
            }
        }

        async fn prepare_claim_takeover_case(
            &self,
            witnessed: bool,
        ) -> (
            &'static str,
            std::path::PathBuf,
            chrono::DateTime<chrono::Utc>,
            crate::db::ClaimedProductCreationJob,
        ) {
            let Self {
                db, first, intent, ..
            } = self;
            let request = if witnessed {
                "crash-after-witness"
            } else {
                "crash-before-witness"
            };
            crate::conversation_actions::accept_project_creation(
                db,
                request,
                "worker-project",
                intent,
            )
            .await
            .unwrap();
            let now = phoenix_time::utc_now();
            db.test_set_product_creation_now(now);
            let old = db
                .claim_product_creation(
                    request,
                    "old-worker",
                    "old-claim",
                    now,
                    chrono::Duration::seconds(10),
                )
                .await
                .unwrap()
                .unwrap();
            let repo = std::fs::canonicalize(first).unwrap();
            let repository = repo.to_str().unwrap();
            let (oid, base) = strict_product_creation_pin(&repo).unwrap();
            assert!(db
                .observe_project_creation_root_pin(request, 0, &old.claim, &oid, &base)
                .await
                .unwrap());
            let destination = deterministic_worktree_path(
                repository,
                &format!("{}-root-0", old.job.product_conversation_id),
            );
            let destination_str = destination.to_str().unwrap();
            let reservation = db
                .reserve_project_managed_root(crate::db::ReserveProjectManagedRoot {
                    request_id: request,
                    claim: &old.claim,
                    ordinal: 0,
                    repository,
                    destination: destination_str,
                    oid: &oid,
                    expected_token: Some("stable-witness"),
                })
                .await
                .unwrap()
                .unwrap();
            std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
            crate::git_ops::run_git_for_test(
                &repo,
                &["worktree", "add", "--detach", destination_str, &oid],
            )
            .unwrap();
            assert!(db
                .project_managed_retirement_target(request, 0)
                .await
                .unwrap()
                .is_none());
            if witnessed {
                write_project_creation_owner_witness(
                    &destination,
                    reservation.reservation.ownership_token.as_deref().unwrap(),
                )
                .unwrap();
            }
            let (successor_time, successor) =
                self.claim_takeover_successor(request, now, &old).await;
            (request, destination, successor_time, successor)
        }

        async fn claim_takeover_successor(
            &self,
            request: &str,
            now: chrono::DateTime<chrono::Utc>,
            old: &crate::db::ClaimedProductCreationJob,
        ) -> (
            chrono::DateTime<chrono::Utc>,
            crate::db::ClaimedProductCreationJob,
        ) {
            let Self { db, manager, .. } = self;
            let successor_time = now + chrono::Duration::seconds(11);
            db.test_set_product_creation_now(successor_time);
            let successor = db
                .claim_product_creation(
                    request,
                    "successor",
                    "new-claim",
                    successor_time,
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            assert!(successor.claim.generation > old.claim.generation);
            handle_claimed_creation_failure(manager, old, "old worker stopped")
                .await
                .unwrap();
            assert_eq!(
                db.get_product_creation_job(request)
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                "claimed"
            );
            (successor_time, successor)
        }

        async fn verify_claim_takeover_outcome(
            &self,
            witnessed: bool,
            request: &str,
            destination: &std::path::Path,
            successor_time: chrono::DateTime<chrono::Utc>,
            successor: &crate::db::ClaimedProductCreationJob,
        ) {
            let Self { db, manager, .. } = self;
            let error = process_product_creation_until_closed(manager, successor.clone())
                .await
                .unwrap_err();
            if witnessed {
                assert!(
                    error.contains("did not match a durable checkout and registration pair"),
                    "{error}"
                );
                let observed = db
                    .claimed_project_managed_reservation(request, &successor.claim, 0)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(observed.reservation.status, "reserved");
                assert_eq!(
                    observed.reservation.ownership_token.as_deref(),
                    Some("stable-witness")
                );
            } else {
                assert!(error.contains("did not match durable ownership"), "{error}");
            }
            handle_claimed_creation_failure(manager, successor, &error)
                .await
                .unwrap();
            let blocked = db.get_product_creation_job(request).await.unwrap().unwrap();
            assert_eq!(blocked.status, "cleanup_ambiguous");
            assert!(blocked.last_error.unwrap().contains(&error));
            assert!(destination.exists());
            assert!(db
                .claim_product_creation(
                    request,
                    "third",
                    "third-claim",
                    successor_time,
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .is_none());
            assert!(db
                .request_product_creation_deletion(request, successor_time)
                .await
                .unwrap());
            let cleanup = db
                .claim_next_product_creation_cleanup(
                    "cleanup",
                    "cleanup-token",
                    successor_time,
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(cleanup.job.request_id, request);
            reconcile_product_creation_cleanup(manager, &cleanup)
                .await
                .unwrap();
            let blocked = db.get_product_creation_job(request).await.unwrap().unwrap();
            assert_eq!(blocked.status, "cleanup_ambiguous");
            let last_error = blocked.last_error.as_deref();
            assert!(
                last_error.is_some_and(|error| error.contains("aggregate-aware recovery")),
                "expected aggregate-aware recovery diagnostic; actual last_error={last_error:?}"
            );
            assert!(destination.exists());
            assert_eq!(
                db.get_product_creation_resource_reservations(request)
                    .await
                    .unwrap()
                    .len(),
                1
            );
        }

        async fn verify_unrelated_occupant_is_not_adopted(&self) {
            let Self {
                db,
                manager,
                first,
                intent,
                claimed,
                ..
            } = self;
            db.test_set_product_creation_now(phoenix_time::utc_now());
            // An unrelated occupant at another accepted request's deterministic path is never adopted.
            crate::conversation_actions::accept_project_creation(
                db,
                "occupant-request",
                "worker-project",
                intent,
            )
            .await
            .unwrap();
            let occupied = db
                .claim_product_creation(
                    "occupant-request",
                    "worker",
                    "other-token",
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            let first_workspace = db
                .claimed_project_workspace("worker-project-request", &claimed.claim)
                .await
                .unwrap()
                .unwrap();
            let second_workspace = db
                .claimed_project_workspace("occupant-request", &occupied.claim)
                .await
                .unwrap()
                .unwrap();
            Self::verify_unrelated_workspace_paths(
                claimed,
                &occupied,
                &first_workspace,
                &second_workspace,
            );
            assert!(propose_project_workspace_paths(
                &first_workspace,
                "AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA",
                &[None, None],
            )
            .is_err());
            let canonical_repo = std::fs::canonicalize(first).unwrap();
            let occupied_path = deterministic_worktree_path(
                canonical_repo.to_str().unwrap(),
                &format!("{}-root-0", occupied.job.product_conversation_id),
            );
            std::fs::create_dir_all(&occupied_path).unwrap();
            std::fs::write(occupied_path.join("foreign"), b"keep").unwrap();
            assert!(process_claimed_product_creation(manager, &occupied)
                .await
                .is_err());
            assert_eq!(
                std::fs::read(occupied_path.join("foreign")).unwrap(),
                b"keep"
            );
        }

        fn verify_unrelated_workspace_paths(
            claimed: &crate::db::ClaimedProductCreationJob,
            occupied: &crate::db::ClaimedProductCreationJob,
            first_workspace: &crate::db::AcceptedProjectWorkspace,
            second_workspace: &crate::db::AcceptedProjectWorkspace,
        ) {
            assert_eq!(first_workspace.roots, second_workspace.roots);
            assert_ne!(
                claimed.job.product_conversation_id,
                occupied.job.product_conversation_id
            );
            let first_paths = propose_project_workspace_paths(
                first_workspace,
                claimed.job.product_conversation_id.as_str(),
                &[None, None],
            )
            .unwrap();
            let second_paths = propose_project_workspace_paths(
                second_workspace,
                occupied.job.product_conversation_id.as_str(),
                &[None, None],
            )
            .unwrap();
            assert_eq!(
                path_leaf(first_paths.composed_workspace_path.as_deref().unwrap()),
                format!("{}-workspace", claimed.job.product_conversation_id)
            );
            assert_eq!(
                path_leaf(second_paths.composed_workspace_path.as_deref().unwrap()),
                format!("{}-workspace", occupied.job.product_conversation_id)
            );
            assert_ne!(
                first_paths.composed_workspace_path,
                second_paths.composed_workspace_path
            );
            for (ordinal, (first_root, second_root)) in first_paths
                .roots
                .iter()
                .zip(&second_paths.roots)
                .enumerate()
            {
                assert_eq!(
                    path_leaf(first_root.exposure_path.as_deref().unwrap()),
                    format!("root-{ordinal}")
                );
                assert_eq!(
                    path_leaf(second_root.exposure_path.as_deref().unwrap()),
                    format!("root-{ordinal}")
                );
                if let (Some(first_checkout), Some(second_checkout)) = (
                    first_root.managed_checkout_path.as_deref(),
                    second_root.managed_checkout_path.as_deref(),
                ) {
                    assert_eq!(
                        path_leaf(first_checkout),
                        format!("{}-root-{ordinal}", claimed.job.product_conversation_id)
                    );
                    assert_eq!(
                        path_leaf(second_checkout),
                        format!("{}-root-{ordinal}", occupied.job.product_conversation_id)
                    );
                    assert_ne!(first_checkout, second_checkout);
                } else {
                    assert_eq!(first_root.managed_checkout_path, None);
                    assert_eq!(second_root.managed_checkout_path, None);
                }
            }
            assert!(uuid::Uuid::parse_str(claimed.job.product_conversation_id.as_str()).is_ok());
            assert!(uuid::Uuid::parse_str(occupied.job.product_conversation_id.as_str()).is_ok());
        }

        async fn verify_worker_readiness_without_publication(&self) {
            let Self {
                temp,
                db,
                manager,
                second,
                claimed,
                ..
            } = self;
            let result = process_claimed_product_creation(manager, claimed).await;
            assert!(result.unwrap_err().contains("publication is blocked"));
            let accepted = db
                .claimed_project_workspace("worker-project-request", &claimed.claim)
                .await
                .unwrap()
                .unwrap();
            assert!(admit_isolated_mixed_project(&accepted).is_ok());
            let mut unsupported = accepted.clone();
            unsupported.roots.pop();
            assert!(admit_isolated_mixed_project(&unsupported).is_err());
            unsupported = accepted.clone();
            unsupported.roots[1] = unsupported.roots[0].clone();
            assert!(admit_isolated_mixed_project(&unsupported).is_err());
            let ready = observe_complete_project_readiness(manager, claimed, accepted.clone())
                .await
                .unwrap();
            assert_eq!(ready.roots.len(), 2);
            let plan = db
                .load_or_create_project_workspace_plan(
                    "worker-project-request",
                    &claimed.claim,
                    |_, _| panic!("the persisted mixed-root plan must replay"),
                )
                .await
                .unwrap();
            let workspace = plan.owned_workspace_path.as_deref().unwrap();
            assert!(Path::new(workspace).is_dir());
            assert!(matches!(
                &ready.roots[0],
                ReadyProjectRoot::Managed { ordinal: 0, .. }
            ));
            assert!(matches!(&ready.roots[1], ReadyProjectRoot::Shared { .. }));
            let mut stale = claimed.clone();
            stale.claim.token = "stale-readiness".into();
            assert!(
                observe_complete_project_readiness(manager, &stale, accepted.clone())
                    .await
                    .is_err()
            );
            assert!(
                realize_owned_project_composition(manager, &stale, &accepted, &ready)
                    .await
                    .is_err()
            );
            assert!(Path::new(plan.owned_workspace_path.as_deref().unwrap()).is_dir());
            let displaced = temp.path().join("original-shared");
            std::fs::rename(second, &displaced).unwrap();
            assert!(
                observe_complete_project_readiness(manager, claimed, accepted.clone())
                    .await
                    .is_err()
            );
            std::fs::create_dir(second).unwrap();
            assert!(
                observe_complete_project_readiness(manager, claimed, accepted.clone())
                    .await
                    .unwrap_err()
                    .contains("identity changed")
            );
            std::fs::remove_dir(second).unwrap();
            std::fs::rename(&displaced, second).unwrap();
            assert_eq!(
                observe_complete_project_readiness(manager, claimed, accepted)
                    .await
                    .unwrap(),
                ready
            );
            let no_proposal = |_: &crate::db::AcceptedProjectWorkspace, _: &[Option<String>]| {
                panic!("stored Project plan must replay without a proposal")
            };
            let plan = db
                .load_or_create_project_workspace_plan(
                    "worker-project-request",
                    &claimed.claim,
                    no_proposal,
                )
                .await
                .unwrap();
            assert_eq!(plan.roots.len(), 2);
            let reservation = db
                .claimed_project_managed_reservation("worker-project-request", &claimed.claim, 0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                plan.roots[0].managed_checkout_path.as_deref(),
                Some(reservation.reservation.resource_identity.as_str())
            );
            assert_private_composed_workspace(db, claimed, &plan).await;
        }

        #[allow(
            clippy::too_many_lines,
            reason = "keeps the recovery sequence and evidence together"
        )]
        async fn verify_workspace_plan_recovery_by_successor_worker(&self) {
            let Self {
                db,
                manager,
                claimed,
                ..
            } = self;
            let initial_plan = db
                .load_or_create_project_workspace_plan(
                    "worker-project-request",
                    &claimed.claim,
                    |capture, reserved| {
                        propose_project_workspace_paths_under(
                            capture,
                            claimed.job.product_conversation_id.as_str(),
                            reserved,
                            Some(manager.runtime_home()),
                        )
                        .map_err(crate::db::DbError::ProductCreationIntentInvalid)
                    },
                )
                .await
                .unwrap();
            let destination = PathBuf::from(
                initial_plan.roots[0]
                    .managed_checkout_path
                    .as_deref()
                    .unwrap(),
            );
            assert!(!destination.exists(), "planning must precede git effects");
            assert!(claimed.job.pin_exact_checkout_oid.is_none());

            let successor_time = claimed.claim.lease_until + chrono::Duration::seconds(1);
            db.test_set_product_creation_now(successor_time);
            let successor = db
                .claim_product_creation(
                    "worker-project-request",
                    "successor-worker",
                    "successor-token",
                    successor_time,
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            assert!(successor.claim.generation > claimed.claim.generation);

            let replay_before_first_git_effect = db
                .load_or_create_project_workspace_plan(
                    "worker-project-request",
                    &successor.claim,
                    |_, _| panic!("successor must replay the persisted replacement plan"),
                )
                .await
                .unwrap();
            assert_eq!(replay_before_first_git_effect, initial_plan);
            assert!(
                !destination.exists(),
                "replacement plan replay must precede Git"
            );

            let outcome = process_product_creation_until_closed(manager, successor.clone()).await;
            assert!(outcome.unwrap_err().contains("publication is blocked"));

            let replay = db
                .load_or_create_project_workspace_plan(
                    "worker-project-request",
                    &successor.claim,
                    |_, _| panic!("successor must replay the persisted plan"),
                )
                .await
                .unwrap();
            assert_eq!(replay, initial_plan);
            assert_eq!(
                destination,
                PathBuf::from(replay.roots[0].managed_checkout_path.as_deref().unwrap())
            );
            let (pin, _) = db
                .claimed_project_root_pin("worker-project-request", &successor.claim, 0)
                .await
                .unwrap()
                .expect("successor persisted exact pin");
            assert!(destination.is_dir());
            validate_detached_worktree(&destination, &pin).unwrap();
            let reservation = db
                .claimed_project_managed_reservation("worker-project-request", &successor.claim, 0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reservation.reservation.status, "present");
            assert_eq!(
                reservation.reservation.resource_identity,
                destination.to_string_lossy()
            );
            let token = reservation
                .reservation
                .ownership_token
                .as_deref()
                .expect("successor persisted ownership token");
            assert_eq!(
                read_product_creation_owner_marker(&destination)
                    .unwrap()
                    .as_deref(),
                Some(token)
            );
            assert_private_composed_workspace(db, &successor, &replay).await;
        }

        async fn verify_managed_root_ownership_and_replay(&self) {
            self.verify_managed_root_retirement_observations().await;
            self.verify_managed_root_reservation_fences().await;
            self.verify_managed_root_stale_claim_and_replay().await;
            let Self { db, claimed, .. } = self;
            let no_proposal = |_: &crate::db::AcceptedProjectWorkspace, _: &[Option<String>]| {
                panic!("stored Project plan must replay without a proposal")
            };
            let original = db
                .load_or_create_project_workspace_plan(
                    "worker-project-request",
                    &claimed.claim,
                    no_proposal,
                )
                .await
                .unwrap();
            let next_claim_at = claimed.claim.lease_until + chrono::Duration::seconds(1);
            db.test_set_product_creation_now(next_claim_at);
            let successor = db
                .claim_product_creation(
                    "worker-project-request",
                    "worker-replay",
                    "worker-replay-token",
                    next_claim_at,
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            let no_replay_proposal = |_: &crate::db::AcceptedProjectWorkspace,
                                      _: &[Option<String>]| {
                panic!("stored Project plan must replay without a proposal")
            };
            let replay = db
                .load_or_create_project_workspace_plan(
                    "worker-project-request",
                    &successor.claim,
                    no_replay_proposal,
                )
                .await
                .unwrap();
            assert_eq!(replay, original);
        }

        async fn verify_managed_root_retirement_observations(&self) {
            let Self {
                temp, db, claimed, ..
            } = self;
            let reservation = db
                .claimed_project_managed_reservation("worker-project-request", &claimed.claim, 0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reservation.reservation.status, "present");
            let destination = reservation.reservation.resource_identity.as_str();
            let target = db
                .project_managed_retirement_target("worker-project-request", 0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                observe_managed_retirement_target(&target).unwrap(),
                ManagedRetirementObservation::Present
            );
            let mut wrong = target.identity.clone();
            wrong.file.push('x');
            assert!(!db
                .mark_project_managed_root_present(crate::db::MarkProjectManagedRootPresent {
                    request_id: "worker-project-request",
                    claim: &claimed.claim,
                    ordinal: 0,
                    repository: reservation.checkout.as_str(),
                    destination,
                    oid: reservation.exact_checkout_oid.as_str(),
                    token: reservation.reservation.ownership_token.as_deref().unwrap(),
                    identity: &wrong,
                    registration: target.registration.as_ref().unwrap(),
                })
                .await
                .unwrap());
            assert_eq!(
                db.project_managed_retirement_target("worker-project-request", 0)
                    .await
                    .unwrap()
                    .unwrap(),
                target
            );
            let destination_path = Path::new(destination);
            let displaced_worktree = temp.path().join("retirement-original");
            std::fs::rename(destination_path, &displaced_worktree).unwrap();
            assert_eq!(
                observe_managed_retirement_target(&target).unwrap(),
                ManagedRetirementObservation::Absent
            );
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(temp.path().join("missing-target"), destination_path)
                    .unwrap();
                assert!(observe_managed_retirement_target(&target).is_err());
                std::fs::remove_file(destination_path).unwrap();
            }
            std::fs::create_dir(destination_path).unwrap();
            assert!(observe_managed_retirement_target(&target).is_err());
            std::fs::remove_dir(destination_path).unwrap();
            std::fs::rename(&displaced_worktree, destination_path).unwrap();
            assert_eq!(
                observe_managed_retirement_target(&target).unwrap(),
                ManagedRetirementObservation::Present
            );
        }

        async fn verify_managed_root_reservation_fences(&self) {
            let Self { db, claimed, .. } = self;
            let reservation = db
                .claimed_project_managed_reservation("worker-project-request", &claimed.claim, 0)
                .await
                .unwrap()
                .unwrap();
            let repo = reservation.checkout.as_str();
            let destination = reservation.reservation.resource_identity.as_str();
            let oid = reservation.exact_checkout_oid.as_str();
            let token = reservation.reservation.ownership_token.as_deref().unwrap();
            assert!(!db
                .mark_project_managed_root_present(crate::db::MarkProjectManagedRootPresent {
                    request_id: "worker-project-request",
                    claim: &claimed.claim,
                    ordinal: 0,
                    repository: repo,
                    destination,
                    oid,
                    token: "wrong-token",
                    identity: &crate::db::project_root_capture::DirectoryIdentity::observe(
                        Path::new(destination)
                    )
                    .unwrap(),
                    registration: &test_registration_witness(
                        Path::new(repo),
                        Path::new(destination)
                    ),
                })
                .await
                .unwrap());
            for (repository, destination, expected_token) in [
                (repo, "/wrong/destination", Some("new-token")),
                ("/wrong/repository", destination, Some("new-token")),
                (repo, destination, Some("different-candidate")),
            ] {
                assert!(db
                    .reserve_project_managed_root(crate::db::ReserveProjectManagedRoot {
                        request_id: "worker-project-request",
                        claim: &claimed.claim,
                        ordinal: 0,
                        repository,
                        destination,
                        oid,
                        expected_token,
                    })
                    .await
                    .unwrap()
                    .is_none());
            }
            let reused = db
                .reserve_project_managed_root(crate::db::ReserveProjectManagedRoot {
                    request_id: "worker-project-request",
                    claim: &claimed.claim,
                    ordinal: 0,
                    repository: repo,
                    destination,
                    oid,
                    expected_token: Some(token),
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reused.reservation.ownership_token.as_deref(), Some(token));
        }

        async fn verify_managed_root_stale_claim_and_replay(&self) {
            let Self {
                db,
                first,
                second,
                intent,
                claimed,
                ..
            } = self;
            let reservation = db
                .claimed_project_managed_reservation("worker-project-request", &claimed.claim, 0)
                .await
                .unwrap()
                .unwrap();
            let repo = reservation.checkout.as_str();
            let destination = reservation.reservation.resource_identity.as_str();
            let oid = reservation.exact_checkout_oid.as_str();
            let token = reservation.reservation.ownership_token.as_deref().unwrap();
            let mut invalid_claim = claimed.claim.clone();
            invalid_claim.token = "stale".into();
            assert!(db
                .reserve_project_managed_root(crate::db::ReserveProjectManagedRoot {
                    request_id: "worker-project-request",
                    claim: &invalid_claim,
                    ordinal: 0,
                    repository: repo,
                    destination,
                    oid,
                    expected_token: Some(token),
                })
                .await
                .unwrap()
                .is_none());
            assert!(!db
                .mark_project_managed_root_present(crate::db::MarkProjectManagedRootPresent {
                    request_id: "worker-project-request",
                    claim: &invalid_claim,
                    ordinal: 0,
                    repository: repo,
                    destination,
                    oid,
                    token,
                    identity: &crate::db::project_root_capture::DirectoryIdentity::observe(
                        Path::new(destination)
                    )
                    .unwrap(),
                    registration: &test_registration_witness(
                        Path::new(repo),
                        Path::new(destination)
                    ),
                })
                .await
                .unwrap());
            let job = db
                .get_product_creation_job("worker-project-request")
                .await
                .unwrap()
                .unwrap();
            assert!(job.published_conversation_id.is_none());
            assert!(first.is_dir() && second.is_dir());
            assert_eq!(
                std::fs::read(second.join("keep")).unwrap(),
                b"shared original"
            );
            let mut stale = claimed.claim.clone();
            stale.token = "not-the-owner".into();
            assert!(db
                .claimed_project_workspace("worker-project-request", &stale)
                .await
                .is_err());
            db.archive_project_blueprint("worker-project")
                .await
                .unwrap();
            let replay = crate::conversation_actions::accept_project_creation(
                db,
                "worker-project-request",
                "worker-project",
                intent,
            )
            .await
            .unwrap();
            assert!(matches!(
                replay,
                crate::db::ProductCreationAcceptOutcome::Replayed(_)
            ));
        }
    }

    fn path_leaf(path: &str) -> &str {
        Path::new(path).file_name().unwrap().to_str().unwrap()
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "keeps interruption and replacement evidence together"
    )]
    async fn successor_worker_recovers_mixed_plan_after_durable_pair() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            first,
            second,
            claimed,
            ..
        } = &state;
        let request = "worker-project-request";
        let accepted = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let pins = resolve_project_root_pins(manager, claimed, &accepted)
            .await
            .unwrap();
        let initial_plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let destination = PathBuf::from(
            initial_plan.roots[0]
                .managed_checkout_path
                .as_deref()
                .unwrap(),
        );
        let (pin, _) = pins[0].clone().expect("managed root has a pin");
        let repository = first.to_str().unwrap();
        let reservation = db
            .reserve_project_managed_root(crate::db::ReserveProjectManagedRoot {
                request_id: request,
                claim: &claimed.claim,
                ordinal: 0,
                repository,
                destination: destination.to_str().unwrap(),
                oid: &pin,
                expected_token: None,
            })
            .await
            .unwrap()
            .unwrap();
        let token = reservation
            .reservation
            .ownership_token
            .as_deref()
            .unwrap()
            .to_owned();
        observe_ready_managed_project_root(ReadyManagedProjectRootInput {
            manager,
            claimed,
            workspace: &accepted,
            ordinal: 0,
            root: &accepted.roots[0],
            repository,
            pin: pins[0].as_ref().unwrap(),
            planned_checkout_path: destination.to_str().unwrap(),
        })
        .await
        .unwrap();
        let interrupted_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap();
        let shared_identity = match &accepted.roots[1] {
            crate::db::ProjectRootIntent::SharedDirectory { identity, .. } => identity.clone(),
            other => panic!("expected shared directory, got {other:?}"),
        };
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap(),
            shared_identity
        );
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );

        let successor_time = claimed.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(successor_time);
        let successor = db
            .claim_product_creation(
                request,
                "successor-worker",
                "successor-token",
                successor_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(successor.claim.generation > claimed.claim.generation);

        let stale_marked = db
            .mark_project_managed_root_present(crate::db::MarkProjectManagedRootPresent {
                request_id: request,
                claim: &claimed.claim,
                ordinal: 0,
                repository,
                destination: destination.to_str().unwrap(),
                oid: &pin,
                token: &token,
                identity: &interrupted_identity,
                registration: &test_registration_witness(Path::new(repository), &destination),
            })
            .await
            .unwrap();
        assert!(!stale_marked, "interrupted worker's claim is fenced");
        assert_eq!(
            process_product_creation_until_closed(manager, claimed.clone())
                .await
                .unwrap_err(),
            "product creation claim was lost before processing"
        );
        let unpublished = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert!(unpublished.published_product_id.is_none());
        assert!(unpublished.published_conversation_id.is_none());

        let replay = db
            .load_or_create_project_workspace_plan(request, &successor.claim, |_, _| {
                panic!("successor must use the persisted mixed-root plan")
            })
            .await
            .unwrap();
        assert_eq!(replay, initial_plan);
        assert_eq!(
            replay.roots[0].managed_checkout_path.as_deref(),
            Some(destination.to_str().unwrap())
        );
        let outcome = process_product_creation_until_closed(manager, successor.clone()).await;
        assert!(outcome.unwrap_err().contains("publication is blocked"));

        let (successor_pin, _) = db
            .claimed_project_root_pin(request, &successor.claim, 0)
            .await
            .unwrap()
            .expect("successor retains the persisted exact pin");
        assert_eq!(successor_pin, pin);
        let observed = db
            .claimed_project_managed_reservation(request, &successor.claim, 0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            observed.reservation.resource_identity,
            destination.to_string_lossy()
        );
        assert_eq!(
            observed.reservation.ownership_token.as_deref(),
            Some(token.as_str())
        );
        assert_eq!(observed.reservation.status, "present");
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap(),
            interrupted_identity,
            "successor must retain the physical checkout created before interruption"
        );
        assert_eq!(
            std::fs::read_to_string(product_creation_owner_marker_path(&destination).unwrap())
                .unwrap(),
            token
        );
        let lock = RepositoryMutationLock::acquire(Path::new(repository)).unwrap();
        observe_registered_project_worktree(
            &lock,
            &ProjectWorktreeObservationInput {
                reservation: &observed.reservation,
                request_id: request,
                ordinal: 0,
                generation: successor.claim.generation,
            },
            Path::new(repository),
            &destination,
            &pin,
        )
        .unwrap();
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap(),
            shared_identity,
            "shared root identity survives managed-root recovery"
        );
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "keeps interruption and replacement evidence together"
    )]
    async fn claimed_worker_interruption_after_marker_without_pair_is_not_adopted() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            first,
            second,
            claimed,
            ..
        } = &state;
        let request = "worker-project-request";
        let accepted = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let pins = resolve_project_root_pins(manager, claimed, &accepted)
            .await
            .unwrap();
        let initial_plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let destination = PathBuf::from(
            initial_plan.roots[0]
                .managed_checkout_path
                .as_deref()
                .unwrap(),
        );
        let (pin, _) = pins[0].clone().expect("managed root has a pin");
        let repository = first.to_str().unwrap();
        let unrelated_request = "unrelated-occupant-request";
        crate::conversation_actions::accept_project_creation(
            db,
            unrelated_request,
            "worker-project",
            &state.intent,
        )
        .await
        .unwrap();
        let unrelated_job = db
            .get_product_creation_job(unrelated_request)
            .await
            .unwrap()
            .unwrap();
        let unrelated_path = deterministic_worktree_path(
            std::fs::canonicalize(first).unwrap().to_str().unwrap(),
            &format!("{}-root-0", unrelated_job.product_conversation_id),
        );
        std::fs::create_dir_all(&unrelated_path).unwrap();
        std::fs::write(unrelated_path.join("foreign"), b"unrelated occupant").unwrap();
        assert_eq!(accepted.project_id, "worker-project");
        assert_eq!(accepted.roots.len(), 2);
        let accepted_repository_identity = match &accepted.roots[0] {
            crate::db::ProjectRootIntent::ManagedGit {
                configured,
                resolved,
                identity,
            } => {
                assert_eq!(configured, first.to_str().unwrap());
                assert_eq!(
                    resolved,
                    std::fs::canonicalize(first).unwrap().to_str().unwrap()
                );
                assert_eq!(
                    identity,
                    &crate::db::project_root_capture::DirectoryIdentity::observe(first).unwrap()
                );
                identity.clone()
            }
            other => panic!("accepted root 0 must remain the managed checkout: {other:?}"),
        };
        let shared_identity = match &accepted.roots[1] {
            crate::db::ProjectRootIntent::SharedDirectory {
                configured,
                resolved,
                identity,
            } => {
                assert_eq!(configured, second.to_str().unwrap());
                assert_eq!(
                    resolved,
                    std::fs::canonicalize(second).unwrap().to_str().unwrap()
                );
                assert_eq!(
                    identity,
                    &crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap()
                );
                identity.clone()
            }
            other => panic!("accepted root 1 must remain the shared directory: {other:?}"),
        };
        let (_pause_guard, entered, resume_old_worker) =
            install_project_root_creation_pause(manager, request);
        let mut claim_clock = ControlledClaimGuard::install(manager, claimed);
        let old_worker = {
            let manager = Arc::clone(manager);
            let claimed = claimed.clone();
            tokio::spawn(
                async move { process_product_creation_until_closed(&manager, claimed).await },
            )
        };
        phoenix_time::timer::timeout(Duration::from_secs(10), entered)
            .await
            .expect("claimed worker reaches post-worktree hook before timeout")
            .expect("post-worktree hook reports worker arrival");
        claim_clock.observe_renewal().await;
        let old_reservation = db
            .claimed_project_managed_reservation(request, &claimed.claim, 0)
            .await
            .unwrap()
            .unwrap();
        let token = old_reservation
            .reservation
            .ownership_token
            .as_deref()
            .unwrap()
            .to_owned();
        let interrupted_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap();
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap(),
            shared_identity
        );
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );

        let successor_time = claim_clock.now + chrono::Duration::seconds(31);
        db.test_set_product_creation_now(successor_time);
        let successor = db
            .claim_product_creation(
                request,
                "successor-worker",
                "successor-token",
                successor_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(successor.claim.generation > claimed.claim.generation);

        resume_old_worker
            .send(())
            .expect("interrupted worker remains paused until takeover");
        let old_result = phoenix_time::timer::timeout(Duration::from_secs(10), old_worker)
            .await
            .expect("resumed old worker completes before timeout")
            .expect("old worker task joins");
        assert!(
            old_result.unwrap_err().contains("claim changed"),
            "the resumed worker must be fenced before recording presence"
        );
        let stale_marked = db
            .mark_project_managed_root_present(crate::db::MarkProjectManagedRootPresent {
                request_id: request,
                claim: &claimed.claim,
                ordinal: 0,
                repository,
                destination: destination.to_str().unwrap(),
                oid: &pin,
                token: &token,
                identity: &interrupted_identity,
                registration: &test_registration_witness(Path::new(repository), &destination),
            })
            .await
            .unwrap();
        assert!(!stale_marked, "interrupted worker's claim is fenced");
        assert_eq!(
            process_product_creation_until_closed(manager, claimed.clone())
                .await
                .unwrap_err(),
            "product creation claim was lost before processing"
        );
        let unpublished = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert!(unpublished.published_product_id.is_none());
        assert!(unpublished.published_conversation_id.is_none());

        let replay = db
            .load_or_create_project_workspace_plan(request, &successor.claim, |_, _| {
                panic!("successor must use the persisted mixed-root plan")
            })
            .await
            .unwrap();
        assert_eq!(replay, initial_plan);
        assert_eq!(
            replay.roots[0].managed_checkout_path.as_deref(),
            Some(destination.to_str().unwrap())
        );
        let outcome = process_product_creation_until_closed(manager, successor.clone()).await;
        let successor_error = outcome.unwrap_err();
        assert!(successor_error.contains("did not match a durable checkout and registration pair"));

        let unpublished_after_replay = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert!(unpublished_after_replay.published_product_id.is_none());
        assert!(unpublished_after_replay.published_conversation_id.is_none());

        let (successor_pin, _) = db
            .claimed_project_root_pin(request, &successor.claim, 0)
            .await
            .unwrap()
            .expect("successor retains the persisted exact pin");
        assert_eq!(successor_pin, pin);
        let observed = db
            .claimed_project_managed_reservation(request, &successor.claim, 0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            observed.reservation.resource_identity,
            destination.to_string_lossy()
        );
        assert_eq!(
            observed.reservation.ownership_token.as_deref(),
            Some(token.as_str())
        );
        assert_eq!(observed.reservation.status, "reserved");
        assert!(db
            .project_managed_presence_retry_target(request, 0, successor.claim.generation)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap(),
            interrupted_identity,
            "successor must not adopt, replace or delete the marker-only checkout"
        );
        assert_eq!(
            std::fs::read_to_string(product_creation_owner_marker_path(&destination).unwrap())
                .unwrap(),
            token
        );
        handle_claimed_creation_failure(manager, &successor, &successor_error)
            .await
            .unwrap();
        let failed = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert_eq!(failed.status, "cleanup_ambiguous");
        let lock = RepositoryMutationLock::acquire(Path::new(repository)).unwrap();
        observe_registered_project_worktree(
            &lock,
            &ProjectWorktreeObservationInput {
                reservation: &observed.reservation,
                request_id: request,
                ordinal: 0,
                generation: successor.claim.generation,
            },
            Path::new(repository),
            &destination,
            &pin,
        )
        .unwrap();
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap(),
            shared_identity,
            "shared root identity survives managed-root recovery"
        );
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(first).unwrap(),
            accepted_repository_identity,
            "managed source identity is unchanged by successor refusal"
        );
        assert_eq!(
            std::fs::read(unrelated_path.join("foreign")).unwrap(),
            b"unrelated occupant",
            "refusal must preserve an unrelated occupant at its deterministic checkout path"
        );
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "Exercise interruption, takeover and cleanup as one journey"
    )]
    async fn claimed_worker_interruption_before_owner_witness_is_not_adopted_or_removed() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            first,
            second,
            claimed,
            ..
        } = &state;
        let request = "worker-project-request";
        let accepted = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let destination = PathBuf::from(plan.roots[0].managed_checkout_path.as_deref().unwrap());
        let repository = first.to_str().unwrap();
        let shared_identity = match &accepted.roots[1] {
            crate::db::ProjectRootIntent::SharedDirectory { identity, .. } => identity.clone(),
            other => panic!("expected shared directory, got {other:?}"),
        };
        let (_interruption_guard, interrupted) =
            install_project_root_creation_interruption(&destination);
        let result = phoenix_time::timer::timeout(
            Duration::from_secs(30),
            process_product_creation_until_closed(manager, claimed.clone()),
        )
        .await
        .expect("interrupted worker must finish");
        assert!(result
            .unwrap_err()
            .contains("injected interruption after git worktree add, before owner witness"));
        phoenix_time::timer::timeout(Duration::from_secs(10), interrupted)
            .await
            .expect("actual claimed worker reached the post-git-add injection point")
            .expect("injection point reported worker arrival");

        let checkout_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap();
        assert!(!product_creation_owner_marker_path(&destination)
            .unwrap()
            .exists());
        assert!(crate::git_ops::run_git(
            Path::new(repository),
            &["worktree", "list", "--porcelain", "-z"],
        )
        .unwrap()
        .contains(destination.to_str().unwrap()));
        {
            let _released_lock = RepositoryMutationLock::acquire(Path::new(repository)).unwrap();
        }
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap(),
            shared_identity,
            "interruption must not alter the shared root"
        );
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );

        let successor_time = claimed.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(successor_time);
        let successor = db
            .claim_product_creation(
                request,
                "successor-worker",
                "successor-token",
                successor_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(successor.claim.generation > claimed.claim.generation);
        let successor_error = process_product_creation_until_closed(manager, successor.clone())
            .await
            .unwrap_err();
        assert_eq!(
            successor_error,
            "existing staging occupant did not match durable ownership"
        );
        let reservations = db
            .get_product_creation_resource_reservations(request)
            .await
            .unwrap();
        assert!(
            reservations
                .iter()
                .all(|reservation| reservation.status != "present"),
            "an unwitnessed checkout must not become a present owned reservation: {reservations:?}"
        );

        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap(),
            checkout_identity,
            "successor must not remove or replace the unwitnessed checkout"
        );
        assert!(!product_creation_owner_marker_path(&destination)
            .unwrap()
            .exists());
        assert!(crate::git_ops::run_git(
            Path::new(repository),
            &["worktree", "list", "--porcelain", "-z"],
        )
        .unwrap()
        .contains(destination.to_str().unwrap()));
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap(),
            shared_identity
        );
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );
        handle_claimed_creation_failure(manager, &successor, &successor_error)
            .await
            .unwrap();
        let failed = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert_eq!(failed.status, "cleanup_ambiguous");
        assert!(failed
            .last_error
            .as_deref()
            .unwrap()
            .contains(&successor_error));
        assert!(db
            .request_product_creation_deletion(request, successor_time)
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "unwitnessed-cleanup",
                "unwitnessed-cleanup-token",
                successor_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        reconcile_product_creation_cleanup(manager, &cleanup)
            .await
            .unwrap();
        let cleanup_ambiguous = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert_eq!(cleanup_ambiguous.status, "cleanup_ambiguous");
        assert!(cleanup_ambiguous
            .last_error
            .as_deref()
            .unwrap()
            .contains("aggregate-aware recovery"));
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap(),
            checkout_identity,
            "ambiguous cleanup must preserve the unowned checkout"
        );
        assert!(
            crate::git_ops::run_git(
                Path::new(repository),
                &["worktree", "list", "--porcelain", "-z"],
            )
            .unwrap()
            .contains(destination.to_str().unwrap()),
            "ambiguous cleanup must preserve the unowned worktree registration"
        );
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap(),
            shared_identity
        );
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );
        let job = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert!(job.published_product_id.is_none());
        assert!(job.published_conversation_id.is_none());
    }

    #[tokio::test]
    async fn replay_rejects_replaced_composition_parent_without_mutating_it() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            ..
        } = &state;
        let workspace = db
            .claimed_project_workspace("worker-project-request", &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace.clone())
            .await
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(
                "worker-project-request",
                &claimed.claim,
                |_, _| panic!("the persisted workspace plan must replay"),
            )
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.unwrap());
        let parent = destination.parent().unwrap().to_path_buf();

        realize_owned_project_composition(manager, claimed, &workspace, &readiness)
            .await
            .unwrap();
        let authority = db
            .claimed_project_composition_authority("worker-project-request", &claimed.claim)
            .await
            .unwrap()
            .expect("composition authority is durable after first realization");
        let original_parent = parent.with_file_name("owned-project-workspaces-original");
        std::fs::rename(&parent, &original_parent).unwrap();
        std::fs::create_dir(&parent).unwrap();

        let error = realize_owned_project_composition(manager, claimed, &workspace, &readiness)
            .await
            .expect_err("replay must reject a replacement parent");
        assert!(error.contains("physical identity changed"), "{error}");
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0);
        assert_eq!(
            db.claimed_project_composition_authority("worker-project-request", &claimed.claim)
                .await
                .unwrap(),
            Some(authority),
            "failed replay must not replace persisted authority"
        );
        assert!(
            original_parent
                .join(destination.file_name().unwrap())
                .is_dir(),
            "the moved original remains untouched"
        );
    }

    #[tokio::test]
    async fn replay_rejects_missing_composition_parent_without_recreating_it() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            ..
        } = &state;
        let workspace = db
            .claimed_project_workspace("worker-project-request", &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace.clone())
            .await
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(
                "worker-project-request",
                &claimed.claim,
                |_, _| panic!("the persisted workspace plan must replay"),
            )
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.unwrap());
        let parent = destination.parent().unwrap().to_path_buf();

        realize_owned_project_composition(manager, claimed, &workspace, &readiness)
            .await
            .unwrap();
        std::fs::remove_dir_all(&parent).unwrap();
        let error = realize_owned_project_composition(manager, claimed, &workspace, &readiness)
            .await
            .expect_err("replay must reject a missing persisted parent");
        assert!(!error.is_empty());
        assert!(
            !parent.exists(),
            "replay must not recreate an authorized parent"
        );
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "one takeover journey proves stale-worker fencing"
    )]
    async fn realization_takeover_before_authorization_does_not_rename() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            ..
        } = &state;
        let workspace = db
            .claimed_project_workspace("worker-project-request", &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace.clone())
            .await
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(
                "worker-project-request",
                &claimed.claim,
                |_, _| panic!("the persisted workspace plan must replay"),
            )
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.unwrap());
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let resume_rx = std::sync::Mutex::new(resume_rx);
        let reached_tx = std::sync::Mutex::new(Some(reached_tx));
        let before_authorization: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(sender) = reached_tx
                .lock()
                .expect("signal mutex is not poisoned")
                .take()
            {
                let _ = sender.send(());
            }
            resume_rx
                .lock()
                .expect("resume receiver mutex is not poisoned")
                .recv()
                .expect("test releases realization before authorization");
        });
        let manager_for_old = manager.clone();
        let old_claimed = claimed.clone();
        let old_workspace = workspace.clone();
        let old_worker = tokio::spawn(async move {
            let readiness = readiness;
            realize_owned_project_composition_with_test_hooks(
                &manager_for_old,
                &old_claimed,
                &old_workspace,
                &readiness,
                CompositionWorkerTestHooks {
                    before_authorization: Some(before_authorization),
                    ..Default::default()
                },
            )
            .await
        });
        reached_rx
            .await
            .expect("realization reaches the pre-authorization install point");

        let successor_time = claimed.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(successor_time);
        let successor = db
            .claim_product_creation(
                "worker-project-request",
                "successor",
                "successor-token",
                successor_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(successor.claim.generation > claimed.claim.generation);
        resume_tx.send(()).unwrap();
        assert!(old_worker.await.unwrap().is_err());
        assert!(
            !destination.exists(),
            "stale worker must not rename the stage"
        );

        let successor_workspace = db
            .claimed_project_workspace("worker-project-request", &successor.claim)
            .await
            .unwrap()
            .unwrap();
        let successor_readiness =
            observe_complete_project_readiness(manager, &successor, successor_workspace.clone())
                .await
                .unwrap();
        realize_owned_project_composition(
            manager,
            &successor,
            &successor_workspace,
            &successor_readiness,
        )
        .await
        .unwrap();
        assert!(destination.is_dir());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn deletion_reconciles_realized_project_composition_without_touching_shared_roots() {
        use std::os::unix::fs::MetadataExt;

        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            first,
            second,
            claimed,
            ..
        } = &state;
        let request = "worker-project-request";
        let workspace = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace.clone())
            .await
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap());

        realize_owned_project_composition(manager, claimed, &workspace, &readiness)
            .await
            .unwrap();
        assert!(destination.is_dir());
        let directory_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap();
        let link_snapshot = |ordinal| {
            let path = destination.join(format!("root-{ordinal}"));
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            assert!(metadata.file_type().is_symlink());
            let birth = metadata
                .created()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap();
            #[cfg(target_os = "linux")]
            let device = format!(
                "{}:{}",
                libc::major(metadata.dev()),
                libc::minor(metadata.dev())
            );
            #[cfg(not(target_os = "linux"))]
            let device = metadata.dev().to_string();
            (
                std::fs::read_link(path).unwrap(),
                device,
                metadata.ino().to_string(),
                format!("{}:{:09}", birth.as_secs(), birth.subsec_nanos()),
            )
        };
        let links: Vec<_> = (0..2).map(link_snapshot).collect();
        let receipts: Vec<(i64, String, String, String, String, String)> = sqlx::query_as(
            "SELECT ordinal, entry_path, target_path, link_device, link_file, link_birth FROM project_workspace_composition_link_receipts WHERE request_id = ?1 ORDER BY ordinal",
        )
        .bind(request)
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(receipts.len(), links.len());
        for (ordinal, (receipt, (target, device, file, birth))) in
            receipts.iter().zip(&links).enumerate()
        {
            assert_eq!(receipt.0, i64::try_from(ordinal).unwrap());
            assert_eq!(receipt.1, format!("root-{ordinal}"));
            assert_eq!(Path::new(&receipt.2), target);
            assert_eq!((&receipt.3, &receipt.4, &receipt.5), (device, file, birth));
        }
        let shared_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap();
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );
        let deletion_time = phoenix_time::utc_now();
        assert!(db
            .request_product_creation_deletion(request, deletion_time)
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "composition-cleanup",
                "composition-cleanup-token",
                deletion_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.job.request_id, request);
        assert!(matches!(
            db.project_composition_cleanup_state(&cleanup).await.unwrap(),
            crate::db::ProjectCompositionCleanupLookup::Authority(state)
                if state.stage_identity.is_some() && !state.cleanup_intent
        ));

        reconcile_product_creation_cleanup(manager, &cleanup)
            .await
            .unwrap();

        assert!(
            destination.is_dir(),
            "nonempty composition must be retained"
        );
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap(),
            directory_identity
        );
        for (ordinal, original) in links.iter().enumerate() {
            assert_eq!(&link_snapshot(ordinal), original);
        }
        assert_eq!(links[1].0, std::fs::canonicalize(second).unwrap());
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap(),
            shared_identity
        );
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );
        let job = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert_eq!(job.status, "cleanup_ambiguous");
        assert!(job
            .last_error
            .as_deref()
            .unwrap()
            .contains("composition cleanup target contains an unknown entry"));
        assert!(job.published_product_id.is_none());
        assert!(job.published_conversation_id.is_none());
        assert!(db
            .get_product_creation_resource_reservations(request)
            .await
            .unwrap()
            .iter()
            .any(|reservation| reservation.status == "cleanup_required"));
        assert!(first.is_dir());
    }

    #[tokio::test]
    async fn composition_cleanup_conflict_preserves_replacement_and_marks_aggregate_ambiguous() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            second,
            claimed,
            ..
        } = &state;
        let request = "worker-project-request";
        let workspace = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace.clone())
            .await
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap());
        realize_owned_project_composition(manager, claimed, &workspace, &readiness)
            .await
            .unwrap();
        assert!(destination.is_dir());

        std::fs::remove_dir_all(&destination).unwrap();
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("unowned"), b"keep replacement").unwrap();
        let deletion_time = phoenix_time::utc_now();
        assert!(db
            .request_product_creation_deletion(request, deletion_time)
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "composition-conflict-cleanup",
                "composition-conflict-token",
                deletion_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();

        reconcile_product_creation_cleanup(manager, &cleanup)
            .await
            .unwrap();

        let job = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert_eq!(job.status, "cleanup_ambiguous");
        assert!(job
            .last_error
            .as_deref()
            .unwrap()
            .contains("ownership conflict"));
        assert_eq!(
            std::fs::read(destination.join("unowned")).unwrap(),
            b"keep replacement"
        );
        assert!(second.is_dir());
        assert_eq!(
            std::fs::read(second.join("keep")).unwrap(),
            b"shared original"
        );
        assert!(job.published_product_id.is_none());
        assert!(job.published_conversation_id.is_none());
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "one lifecycle test proves authorized install and cleanup serialize"
    )]
    async fn real_cleanup_preserves_installed_workspace_with_unknown_composition_entry() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            ..
        } = &state;
        let request = "worker-project-request";
        let workspace = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace.clone())
            .await
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |_, _| {
                panic!("the persisted workspace plan must replay")
            })
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.unwrap());

        let (installed_tx, installed_rx) = tokio::sync::oneshot::channel();
        let installed_tx = Arc::new(std::sync::Mutex::new(Some(installed_tx)));
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let resume_rx = Arc::new(std::sync::Mutex::new(resume_rx));
        let after_install: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(sender) = installed_tx.lock().unwrap().take() {
                let _ = sender.send(());
            }
            let _ = resume_rx.lock().unwrap().recv();
        });
        let manager_for_install = manager.clone();
        let install_claim = claimed.clone();
        let install_workspace = workspace.clone();
        let install_worker = tokio::spawn(async move {
            realize_owned_project_composition_with_test_hooks(
                &manager_for_install,
                &install_claim,
                &install_workspace,
                &readiness,
                CompositionWorkerTestHooks {
                    after_install: Some(after_install),
                    ..Default::default()
                },
            )
            .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), installed_rx)
            .await
            .expect("install reaches its post-rename hook")
            .expect("install completes while holding the real workspace lock");
        assert!(
            destination.is_dir(),
            "the installed destination exists before cleanup"
        );

        let deletion_time = phoenix_time::utc_now();
        assert!(db
            .request_product_creation_deletion(request, deletion_time)
            .await
            .unwrap());
        db.test_set_product_creation_now(deletion_time);
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "composition-cleanup-contender",
                "composition-cleanup-contender-token",
                deletion_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let persisted_stage_identity = match db
            .project_composition_cleanup_state(&cleanup)
            .await
            .unwrap()
        {
            crate::db::ProjectCompositionCleanupLookup::Authority(state) => {
                assert!(!state.cleanup_intent);
                let identity = state
                    .stage_identity
                    .clone()
                    .expect("persisted stage identity");
                assert_eq!(
                    phoenix_db::project_root_capture::DirectoryIdentity::observe(&destination)
                        .unwrap(),
                    identity,
                    "the destination contains the exact persisted stage identity before cleanup"
                );
                identity
            }
            other => panic!("cleanup authority must be durable: {other:?}"),
        };

        let (contended_tx, contended_rx) = tokio::sync::oneshot::channel();
        let contended_tx = Arc::new(std::sync::Mutex::new(Some(contended_tx)));
        let on_lock_contention: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(sender) = contended_tx.lock().unwrap().take() {
                let _ = sender.send(());
            }
        });
        let after_cleanup_completed: Arc<
            dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
                + Send
                + Sync,
        > = Arc::new(|| Box::pin(async {}));
        let manager_for_cleanup = manager.clone();
        let cleanup_for_worker = cleanup.clone();
        let cleanup_worker = tokio::spawn(async move {
            reconcile_product_creation_cleanup_with_contention_hook(
                &manager_for_cleanup,
                &cleanup_for_worker,
                on_lock_contention,
                Arc::new(|| {}),
                after_cleanup_completed,
            )
            .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), contended_rx)
            .await
            .expect("real cleanup reaches the shared workspace lock acquisition")
            .expect("cleanup observes WouldBlock from the install-held production lock");

        resume_tx.send(()).unwrap();
        let install_result =
            phoenix_time::timer::timeout(std::time::Duration::from_secs(10), install_worker).await;
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), cleanup_worker)
            .await
            .expect("real cleanup returns after observing nonempty composed roots")
            .unwrap()
            .unwrap();
        assert!(
            destination.is_dir(),
            "cleanup preserves the installed workspace when aggregate roots remain"
        );
        assert_eq!(
            phoenix_db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap(),
            persisted_stage_identity,
            "the installed workspace remains intact"
        );
        let destination_leaf = destination.file_name().unwrap().to_str().unwrap();
        let (ownership_token, cleanup_intent, cleanup_completed): (String, i64, i64) =
            sqlx::query_as(
                "SELECT a.ownership_token, s.cleanup_intent, s.cleanup_completed
                 FROM project_workspace_composition_authorities a
                 JOIN project_workspace_composition_stage_claims s USING (request_id)
                 WHERE a.request_id = ?1",
            )
            .bind(request)
            .fetch_one(db.pool())
            .await
            .unwrap();
        let stage_path =
            destination.with_file_name(format!(".{destination_leaf}.stage-{ownership_token}"));
        assert!(
            !stage_path.exists(),
            "install moved the owned stage to the destination"
        );
        assert!(
            cleanup_intent == 0,
            "ambiguous composition cleanup does not record deletion intent"
        );
        assert!(
            cleanup_completed == 0,
            "ambiguous composition cleanup is not reported as complete"
        );
        let install_error = install_result
            .expect("authorized install completes before cleanup proceeds")
            .unwrap()
            .expect_err("deletion revokes the install claim after the rename");
        assert_eq!(
            install_error,
            "Invalid product creation intent: Project creation claim is no longer live"
        );
        let final_job = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert_eq!(final_job.status, "cleanup_ambiguous");
        assert_eq!(
            final_job.last_error.as_deref(),
            Some("Project composition cleanup ownership conflict: composition cleanup target contains an unknown entry")
        );
        assert!(state.first.is_dir());
        assert_eq!(
            std::fs::read(state.second.join("keep")).unwrap(),
            b"shared original"
        );
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "one interleaving test proves cancellation cleanup fences a paused worker"
    )]
    async fn cancellation_after_absent_authority_lookup_finishes_cleanup_before_stale_worker_resumes(
    ) {
        let state = InternalProjectAcceptanceState::setup_all_shared().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            ..
        } = &state;
        let workspace = db
            .claimed_project_workspace(&claimed.job.request_id, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace.clone())
            .await
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(
                &claimed.job.request_id,
                &claimed.claim,
                |_, _| panic!("the persisted workspace plan must replay"),
            )
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.unwrap());
        let parent = destination.parent().unwrap();
        let parent_entries = || {
            let mut entries = std::fs::read_dir(parent)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>();
            entries.sort();
            entries
        };
        let entries_before = parent_entries();
        let (paused_tx, paused_rx) = tokio::sync::oneshot::channel();
        let paused_tx = Arc::new(std::sync::Mutex::new(Some(paused_tx)));
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let resume_rx = Arc::new(std::sync::Mutex::new(resume_rx));
        let after_lookup: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(sender) = paused_tx.lock().unwrap().take() {
                let _ = sender.send(());
            }
            resume_rx
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("test releases worker after cancellation cleanup");
        });
        let manager_for_worker = manager.clone();
        let claimed_for_worker = claimed.clone();
        let workspace_for_worker = workspace.clone();
        let worker = tokio::spawn(async move {
            realize_owned_project_composition_with_test_hooks(
                &manager_for_worker,
                &claimed_for_worker,
                &workspace_for_worker,
                &readiness,
                CompositionWorkerTestHooks {
                    after_absent_authority_lookup: Some(after_lookup),
                    ..Default::default()
                },
            )
            .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), paused_rx)
            .await
            .expect("worker pauses after the real absent-authority lookup")
            .expect("lookup hook signals once");
        assert!(db
            .claimed_project_composition_authority(&claimed.job.request_id, &claimed.claim)
            .await
            .unwrap()
            .is_none());

        let cancelled_at = phoenix_time::utc_now();
        assert!(db
            .cancel_product_creation(&claimed.job.request_id, cancelled_at)
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cancelled-composition-cleanup",
                "cancelled-composition-cleanup-token",
                cancelled_at,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .expect("cancellation creates a cleanup claim");
        assert!(matches!(
            db.project_composition_cleanup_state(&cleanup)
                .await
                .unwrap(),
            crate::db::ProjectCompositionCleanupLookup::NoAuthority
        ));
        reconcile_product_creation_cleanup(manager, &cleanup)
            .await
            .expect("no-authority cleanup finalizes without composition filesystem work");
        assert_eq!(
            db.get_product_creation_job(&claimed.job.request_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "cancelled"
        );
        assert_eq!(parent_entries(), entries_before);
        assert!(!destination.exists());

        resume_tx.send(()).unwrap();
        assert_eq!(
            phoenix_time::timer::timeout(std::time::Duration::from_secs(10), worker)
                .await
                .expect("stale worker exits")
                .unwrap()
                .expect_err("the cancelled claim is fenced before staging"),
            "Invalid product creation intent: Project creation claim is no longer live"
        );
        assert_eq!(parent_entries(), entries_before);
        assert!(!destination.exists());
        assert!(matches!(
            db.project_composition_cleanup_state(&cleanup)
                .await
                .unwrap(),
            crate::db::ProjectCompositionCleanupLookup::ClaimExpired
        ));
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "one interleaving test proves authority and stale-claim fencing"
    )]
    async fn authority_commit_before_cleanup_wins_no_stage_lock_and_fences_stale_worker() {
        let state = InternalProjectAcceptanceState::setup_all_shared().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            ..
        } = &state;
        let workspace = db
            .claimed_project_workspace(&claimed.job.request_id, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace.clone())
            .await
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(
                &claimed.job.request_id,
                &claimed.claim,
                |_, _| panic!("the persisted workspace plan must replay"),
            )
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.unwrap());
        let parent = destination.parent().unwrap();
        let (paused_tx, paused_rx) = tokio::sync::oneshot::channel();
        let paused_tx = Arc::new(std::sync::Mutex::new(Some(paused_tx)));
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let resume_rx = Arc::new(std::sync::Mutex::new(resume_rx));
        let after_commit: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(sender) = paused_tx.lock().unwrap().take() {
                let _ = sender.send(());
            }
            resume_rx
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("test releases committed-authority worker after no-stage cleanup");
        });
        let manager_for_worker = manager.clone();
        let claimed_for_worker = claimed.clone();
        let workspace_for_worker = workspace.clone();
        let worker = tokio::spawn(async move {
            realize_owned_project_composition_with_test_hooks(
                &manager_for_worker,
                &claimed_for_worker,
                &workspace_for_worker,
                &readiness,
                CompositionWorkerTestHooks {
                    after_authority_commit: Some(after_commit),
                    ..Default::default()
                },
            )
            .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), paused_rx)
            .await
            .expect("worker pauses after the real authority commit")
            .expect("commit hook signals once");
        let authority = db
            .claimed_project_composition_authority(&claimed.job.request_id, &claimed.claim)
            .await
            .unwrap()
            .expect("authority is committed before the hook fires");
        let cancelled_at = phoenix_time::utc_now();
        assert!(db
            .cancel_product_creation(&claimed.job.request_id, cancelled_at)
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "authority-composition-cleanup",
                "authority-composition-cleanup-token",
                cancelled_at,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .expect("cancellation creates a cleanup claim");
        assert!(matches!(
            db.project_composition_cleanup_state(&cleanup).await.unwrap(),
            crate::db::ProjectCompositionCleanupLookup::Authority(state)
                if state.authority == authority && state.stage_identity.is_none()
        ));
        let (a_locked_tx, a_locked_rx) = tokio::sync::oneshot::channel();
        let a_locked_tx = Arc::new(std::sync::Mutex::new(Some(a_locked_tx)));
        let (resume_a_tx, resume_a_rx) = std::sync::mpsc::channel();
        let resume_a_rx = Arc::new(std::sync::Mutex::new(resume_a_rx));
        let after_a_lock: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(sender) = a_locked_tx.lock().unwrap().take() {
                let _ = sender.send(());
            }
            resume_a_rx
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("test releases expired cleanup claimant A");
        });
        let manager_for_a = manager.clone();
        let cleanup_for_a = cleanup.clone();
        let claimant_a = tokio::spawn(async move {
            reconcile_product_creation_cleanup_with_contention_hook(
                &manager_for_a,
                &cleanup_for_a,
                Arc::new(|| {}),
                after_a_lock,
                Arc::new(|| Box::pin(async {})),
            )
            .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), a_locked_rx)
            .await
            .expect("claimant A acquires the real no-stage cleanup lock")
            .expect("claimant A lock hook signals once");

        let takeover_at = cleanup.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(takeover_at);
        let cleanup_b = db
            .claim_next_product_creation_cleanup(
                "authority-composition-cleanup-successor",
                "authority-composition-cleanup-successor-token",
                takeover_at,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .expect("expired claimant A is replaced by claimant B");
        let (contended_tx, contended_rx) = tokio::sync::oneshot::channel();
        let contended_tx = Arc::new(std::sync::Mutex::new(Some(contended_tx)));
        let on_lock_contention: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(sender) = contended_tx.lock().unwrap().take() {
                let _ = sender.send(());
            }
        });
        let (completed_tx, completed_rx) = tokio::sync::oneshot::channel();
        let completed_tx = Arc::new(std::sync::Mutex::new(Some(completed_tx)));
        let (resume_cleanup_tx, resume_cleanup_rx) = tokio::sync::oneshot::channel();
        let resume_cleanup_rx = Arc::new(std::sync::Mutex::new(Some(resume_cleanup_rx)));
        let after_cleanup_completed: Arc<
            dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
                + Send
                + Sync,
        > = Arc::new(move || {
            if let Some(sender) = completed_tx.lock().unwrap().take() {
                let _ = sender.send(());
            }
            let receiver = resume_cleanup_rx.lock().unwrap().take();
            Box::pin(async move {
                let _ = receiver
                    .expect("cleanup resume receiver is used once")
                    .await;
            })
        });
        let manager_for_cleanup = manager.clone();
        let cleanup_for_worker = cleanup_b.clone();
        let cleanup_worker = tokio::spawn(async move {
            reconcile_product_creation_cleanup_with_contention_hook(
                &manager_for_cleanup,
                &cleanup_for_worker,
                on_lock_contention,
                Arc::new(|| {}),
                after_cleanup_completed,
            )
            .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), contended_rx)
            .await
            .expect("claimant B reaches actual no-stage lock acquisition")
            .expect("claimant B observes WouldBlock while claimant A holds the lock");

        resume_a_tx.send(()).unwrap();
        assert!(
            phoenix_time::timer::timeout(std::time::Duration::from_secs(10), claimant_a)
                .await
                .expect("expired claimant A exits after releasing the lock")
                .unwrap()
                .is_err(),
            "claimant A must be fenced by claimant B's refreshed cleanup claim"
        );
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), completed_rx)
            .await
            .expect("claimant B completes no-stage cleanup after acquiring the lock")
            .expect("claimant B completion hook signals once");
        let cleanup_marker = match db
            .project_composition_cleanup_state(&cleanup_b)
            .await
            .unwrap()
        {
            crate::db::ProjectCompositionCleanupLookup::Authority(state) => *state,
            other => panic!("cleanup authority remains durable before finalization: {other:?}"),
        };
        assert!(cleanup_marker.no_stage_cleanup_completed);
        assert!(cleanup_marker.stage_identity.is_none());

        resume_cleanup_tx.send(()).unwrap();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), cleanup_worker)
            .await
            .expect("cleanup finalization completes")
            .unwrap()
            .expect("claimant B finalizes authority-backed no-stage cleanup");
        assert_eq!(
            db.get_product_creation_job(&claimed.job.request_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "cancelled"
        );
        let mut entries_after_cleanup = std::fs::read_dir(parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        entries_after_cleanup.sort();
        let stage_path = parent.join(format!(
            ".{}.stage-{}",
            destination.file_name().unwrap().to_str().unwrap(),
            authority.ownership_token
        ));
        assert!(!stage_path.exists());
        assert!(!destination.exists());

        resume_tx.send(()).unwrap();
        assert!(
            phoenix_time::timer::timeout(std::time::Duration::from_secs(10), worker)
                .await
                .expect("stale worker exits")
                .unwrap()
                .is_err()
        );
        let mut entries_after_worker = std::fs::read_dir(parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        entries_after_worker.sort();
        assert_eq!(entries_after_worker, entries_after_cleanup);
        assert!(
            !stage_path.exists(),
            "stale worker must not create its stage"
        );
        assert!(
            !destination.exists(),
            "stale worker must not install a workspace"
        );
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "one lifecycle test proves serialized recovery"
    )]
    async fn live_successor_realization_waits_for_locked_install_and_reconciles_same_directory() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            ..
        } = &state;
        let workspace = db
            .claimed_project_workspace("worker-project-request", &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace.clone())
            .await
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(
                "worker-project-request",
                &claimed.claim,
                |_, _| panic!("the persisted workspace plan must replay"),
            )
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.unwrap());
        let (authorized_tx, authorized_rx) = tokio::sync::oneshot::channel();
        let authorized_tx = Arc::new(std::sync::Mutex::new(Some(authorized_tx)));
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let resume_rx = Arc::new(std::sync::Mutex::new(resume_rx));
        let after_authorization: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(authorized_tx) = authorized_tx.lock().unwrap().take() {
                let _ = authorized_tx.send(());
            }
            resume_rx
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("test releases post-authorization realization");
        });
        let manager_for_old = manager.clone();
        let old_claimed = claimed.clone();
        let old_workspace = workspace.clone();
        let old_worker = tokio::spawn(async move {
            realize_owned_project_composition_with_test_hooks(
                &manager_for_old,
                &old_claimed,
                &old_workspace,
                &readiness,
                CompositionWorkerTestHooks {
                    after_authorization: Some(after_authorization),
                    ..Default::default()
                },
            )
            .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), authorized_rx)
            .await
            .expect("predecessor reaches post-authorization hook")
            .expect("predecessor has passed real DB authorization while holding the lock");

        let takeover_at = claimed.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(takeover_at);
        let successor = db
            .claim_product_creation(
                "worker-project-request",
                "successor",
                "successor-token",
                takeover_at,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let successor_workspace = db
            .claimed_project_workspace("worker-project-request", &successor.claim)
            .await
            .unwrap()
            .unwrap();
        let successor_readiness =
            observe_complete_project_readiness(manager, &successor, successor_workspace.clone())
                .await
                .unwrap();
        let (lock_contention_tx, lock_contention_rx) = tokio::sync::oneshot::channel();
        let lock_contention_tx = Arc::new(std::sync::Mutex::new(Some(lock_contention_tx)));
        let lock_contention: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(sender) = lock_contention_tx.lock().unwrap().take() {
                let _ = sender.send(());
            }
        });
        let manager_for_successor = manager.clone();
        let successor_worker = tokio::spawn(async move {
            realize_owned_project_composition_with_test_hooks(
                &manager_for_successor,
                &successor,
                &successor_workspace,
                &successor_readiness,
                CompositionWorkerTestHooks {
                    on_lock_contention: Some(lock_contention),
                    ..Default::default()
                },
            )
            .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), lock_contention_rx)
            .await
            .expect("successor reaches production lock acquisition")
            .expect("production lock acquisition reports WouldBlock while predecessor holds it");

        resume_tx.send(()).unwrap();
        assert!(
            phoenix_time::timer::timeout(std::time::Duration::from_secs(10), old_worker)
                .await
                .expect("predecessor realization completes")
                .unwrap()
                .is_err()
        );
        let installed_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), successor_worker)
            .await
            .expect("successor acquires lock and realizes workspace")
            .unwrap()
            .unwrap();
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap(),
            installed_identity,
            "actual successor realization reconciles the exact installed directory"
        );
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "one takeover journey proves composition remains private"
    )]
    async fn composition_takeover_before_authorization_preserves_stage_without_rename() {
        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState { db, manager, .. } = &state;
        let request = "takeover-before-install-cas";
        crate::conversation_actions::accept_project_creation(
            db,
            request,
            "worker-project",
            &state.intent,
        )
        .await
        .unwrap();
        let old = db
            .claim_product_creation(
                request,
                "old-worker",
                "old-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(request, &old.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    old.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let workspace = db
            .claimed_project_workspace(request, &old.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, &old, workspace)
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap());
        let parent = destination.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&parent).unwrap();
        let parent_identity =
            super::super::project_workspace_composition::parent_identity(&parent).unwrap();
        let authority = db
            .establish_project_composition_authority(
                request,
                &old.job.product_conversation_id,
                &old.claim,
                &plan,
                "old-owner",
                &parent_identity,
            )
            .await
            .unwrap();
        let lock = super::super::project_workspace_composition::acquire_workspace_lock(
            &parent,
            &destination,
        )
        .unwrap();
        let stage_identity =
            super::super::project_workspace_composition::prepare_stage(&authority, &parent)
                .unwrap();
        let stage_identity = db
            .claim_project_composition_stage(request, &old.claim, &authority, &stage_identity)
            .await
            .unwrap();
        let receipts =
            create_test_composition_links(db, &old, &plan, &readiness, &authority, &stage_identity)
                .await;
        let staged_path = parent.join(format!(
            ".{}.stage-{}",
            destination.file_name().unwrap().to_str().unwrap(),
            authority.ownership_token
        ));
        let before =
            crate::db::project_root_capture::DirectoryIdentity::observe(&staged_path).unwrap();
        assert_eq!(before, stage_identity);

        let takeover_time = old.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(takeover_time);
        let successor = db
            .claim_product_creation(
                request,
                "successor",
                "successor-token",
                takeover_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(successor.claim.generation > old.claim.generation);

        let (authorization_tx, authorization_rx) = tokio::sync::oneshot::channel();
        let mut authorization_tx = Some(authorization_tx);
        let db_for_install = db.clone();
        let authority_for_install = authority.clone();
        let request_for_install = request.to_owned();
        let claim_for_install = old.claim.clone();
        let stage_for_install = stage_identity.clone();
        let install_authority = authority.clone();
        let install_parent = parent.clone();
        let receipts_for_install = receipts.clone();
        let install = tokio::task::spawn_blocking(move || {
            let validation_authority = install_authority.clone();
            let validation_parent = install_parent.clone();
            let validation_stage = stage_for_install.clone();
            let result = super::super::project_workspace_composition::install_with_receipts(
                &install_authority,
                &install_parent,
                &stage_for_install,
                &receipts_for_install,
                || {
                    let _ = authorization_tx
                        .take()
                        .expect("install reaches authorization once")
                        .send(());
                    tokio::runtime::Handle::current()
                        .block_on(db_for_install.authorize_project_composition_install(
                            &request_for_install,
                            &claim_for_install,
                            &authority_for_install,
                            &stage_for_install,
                        ))
                        .map_err(|error| error.to_string())
                },
                || {
                    super::super::project_workspace_composition::validate_project_composition_link_inventory(
                        &validation_authority,
                        &validation_parent,
                        &validation_stage,
                        &receipts_for_install,
                    )
                },
            );
            drop(lock);
            result
        });
        authorization_rx
            .await
            .expect("stale installer reaches the real authorization callback");
        assert!(
            install.await.unwrap().is_err(),
            "stale owner must fail the real install CAS"
        );
        assert!(
            !destination.exists(),
            "takeover before authorization must not rename"
        );
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&staged_path).unwrap(),
            before,
            "the exact staged directory remains available to the successor"
        );
    }

    #[tokio::test]
    async fn legacy_composition_authority_replays_without_v2_parent() {
        let state = InternalProjectAcceptanceState::setup_without_parent().await;
        let (workspace, plan, legacy_parent) = state.create_legacy_composition_plan().await;
        let destination = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap());
        let parent_identity =
            super::super::project_workspace_composition::parent_identity(&legacy_parent).unwrap();
        let authority = state
            .db
            .establish_project_composition_authority(
                &state.claimed.job.request_id,
                &state.claimed.job.product_conversation_id,
                &state.claimed.claim,
                &plan,
                "legacy-authority-replay-token",
                &parent_identity,
            )
            .await
            .unwrap();

        let readiness =
            observe_complete_project_readiness(&state.manager, &state.claimed, workspace.clone())
                .await
                .expect("worker readiness uses persisted legacy authority without a v2 binding");
        realize_owned_project_composition(&state.manager, &state.claimed, &workspace, &readiness)
            .await
            .expect("real worker replay uses the persisted legacy authority");

        let replayed = state
            .db
            .claimed_project_composition_authority(
                &state.claimed.job.request_id,
                &state.claimed.claim,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(replayed, authority);
        assert!(destination.is_dir());
        assert_private_composed_workspace(&state.db, &state.claimed, &plan).await;

        let installed_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap();

        let takeover_at = state.claimed.claim.lease_until + chrono::Duration::seconds(1);
        state.db.test_set_product_creation_now(takeover_at);
        let successor = state
            .db
            .claim_product_creation(
                &state.claimed.job.request_id,
                "legacy-authority-successor",
                "legacy-authority-successor-token",
                takeover_at,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let successor_workspace = state
            .db
            .claimed_project_workspace(&successor.job.request_id, &successor.claim)
            .await
            .unwrap()
            .unwrap();
        let successor_readiness = observe_complete_project_readiness(
            &state.manager,
            &successor,
            successor_workspace.clone(),
        )
        .await
        .expect("successor replays the durable legacy authority without a v2 parent");
        realize_owned_project_composition(
            &state.manager,
            &successor,
            &successor_workspace,
            &successor_readiness,
        )
        .await
        .expect("successor worker reconciles the installed legacy composition");
        let successor_authority = state
            .db
            .claimed_project_composition_authority(&successor.job.request_id, &successor.claim)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(successor_authority, authority);
        assert_private_composed_workspace(&state.db, &successor, &plan).await;
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap(),
            installed_identity,
            "successor realization leaves the exact installed directory in place"
        );
        assert!(!state
            .manager
            .runtime_home()
            .join("owned-project-workspaces-v2")
            .exists());
    }

    #[tokio::test]
    async fn authorityless_legacy_plan_is_refused_even_when_v2_parent_is_available() {
        let state = InternalProjectAcceptanceState::setup_all_shared().await;
        let (_workspace, plan, legacy_parent) = state.create_legacy_composition_plan().await;
        let destination = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap());
        let entries_before = std::fs::read_dir(&legacy_parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();

        let error = observe_complete_project_readiness(
            &state.manager,
            &state.claimed,
            state
                .db
                .claimed_project_workspace(&state.claimed.job.request_id, &state.claimed.claim)
                .await
                .unwrap()
                .unwrap(),
        )
        .await
        .expect_err("authority-less legacy plan must not be rebound to v2");
        assert!(
            error.contains("has no persisted authority; refusing v2 binding"),
            "{error}"
        );
        assert!(legacy_parent.is_dir());
        assert!(
            !destination.exists(),
            "refusal must not bootstrap legacy staging"
        );
        let entries_after = std::fs::read_dir(&legacy_parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(
            entries_after, entries_before,
            "refusal must not create a stage or lock"
        );
        assert!(state
            .db
            .claimed_project_composition_authority(
                &state.claimed.job.request_id,
                &state.claimed.claim,
            )
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn single_root_creation_service_remains_available_without_composition_parent() {
        let state = InternalProjectAcceptanceState::setup_single_root_without_parent().await;
        let workspace = state
            .db
            .claimed_project_workspace(&state.claimed.job.request_id, &state.claimed.claim)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(workspace.roots.len(), 1);
        assert!(!state
            .manager
            .runtime_home()
            .join("owned-project-workspaces-v2")
            .exists());

        let readiness =
            observe_complete_project_readiness(&state.manager, &state.claimed, workspace.clone())
                .await
                .expect("single-root readiness does not require the composition parent");
        realize_owned_project_composition(&state.manager, &state.claimed, &workspace, &readiness)
            .await
            .expect("single-root realization does not require the composition parent");

        assert!(!state
            .manager
            .runtime_home()
            .join("owned-project-workspaces-v2")
            .exists());
    }

    #[tokio::test]
    async fn fresh_multi_root_readiness_requires_parent_before_managed_root_materialization() {
        let state = InternalProjectAcceptanceState::setup_without_parent().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            ..
        } = &state;
        let workspace = db
            .claimed_project_workspace(&claimed.job.request_id, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let plan = db
            .load_or_create_project_workspace_plan(
                &claimed.job.request_id,
                &claimed.claim,
                |capture, reserved| {
                    propose_project_workspace_paths_under(
                        capture,
                        claimed.job.product_conversation_id.as_str(),
                        reserved,
                        Some(manager.runtime_home()),
                    )
                    .map_err(crate::db::DbError::ProductCreationIntentInvalid)
                },
            )
            .await
            .unwrap();
        let managed_checkout = PathBuf::from(
            plan.roots[0]
                .managed_checkout_path
                .as_deref()
                .expect("first fixture root is managed"),
        );
        assert!(!managed_checkout.exists());
        assert!(!manager
            .runtime_home()
            .join("owned-project-workspaces-v2")
            .exists());

        let error = observe_complete_project_readiness(manager, claimed, workspace)
            .await
            .expect_err("fresh multi-root readiness requires a startup-established parent");
        assert!(
            error.contains("has not been initialized at startup"),
            "{error}"
        );
        assert!(
            !managed_checkout.exists(),
            "unavailable composition parent must fail before managed checkout creation"
        );
        let reservations: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM project_managed_scope_roots")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(reservations, 0, "parent gate precedes root reservation");
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "keeps the cancellation and claim-takeover ordering evidence together"
    )]
    async fn composition_install_authorization_orders_cancellation_and_claim_takeover() {
        use std::sync::{Arc, Barrier};

        let state = InternalProjectAcceptanceState::setup().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            ..
        } = &state;
        let cancelled_request = "cancel-before-cas-request";
        crate::conversation_actions::accept_project_creation(
            db,
            cancelled_request,
            "worker-project",
            &state.intent,
        )
        .await
        .unwrap();
        let cancelled_claim = db
            .claim_product_creation(
                cancelled_request,
                "cancel-before-cas-worker",
                "cancel-before-cas-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let cancelled_plan = db
            .load_or_create_project_workspace_plan(
                cancelled_request,
                &cancelled_claim.claim,
                |capture, reserved| {
                    propose_project_workspace_paths_under(
                        capture,
                        cancelled_claim.job.product_conversation_id.as_str(),
                        reserved,
                        Some(manager.runtime_home()),
                    )
                    .map_err(crate::db::DbError::ProductCreationIntentInvalid)
                },
            )
            .await
            .unwrap();
        let cancelled_workspace = db
            .claimed_project_workspace(cancelled_request, &cancelled_claim.claim)
            .await
            .unwrap()
            .unwrap();
        let cancelled_readiness =
            observe_complete_project_readiness(manager, &cancelled_claim, cancelled_workspace)
                .await
                .unwrap();
        let cancelled_path = PathBuf::from(cancelled_plan.owned_workspace_path.as_deref().unwrap());
        let cancelled_parent = cancelled_path.parent().unwrap();
        std::fs::create_dir_all(cancelled_parent).unwrap();
        let cancelled_parent_identity =
            super::super::project_workspace_composition::parent_identity(cancelled_parent).unwrap();
        let cancelled_authority = db
            .establish_project_composition_authority(
                cancelled_request,
                &cancelled_claim.job.product_conversation_id,
                &cancelled_claim.claim,
                &cancelled_plan,
                "cancel-before-cas-owner",
                &cancelled_parent_identity,
            )
            .await
            .unwrap();
        let cancelled_lock = super::super::project_workspace_composition::acquire_workspace_lock(
            cancelled_parent,
            &cancelled_path,
        )
        .unwrap();
        let cancelled_stage = super::super::project_workspace_composition::prepare_stage(
            &cancelled_authority,
            cancelled_parent,
        )
        .unwrap();
        let cancelled_stage = db
            .claim_project_composition_stage(
                cancelled_request,
                &cancelled_claim.claim,
                &cancelled_authority,
                &cancelled_stage,
            )
            .await
            .unwrap();
        let cancelled_receipts = create_test_composition_links(
            db,
            &cancelled_claim,
            &cancelled_plan,
            &cancelled_readiness,
            &cancelled_authority,
            &cancelled_stage,
        )
        .await;
        let cancelled_stage_path = cancelled_parent.join(format!(
            ".{}.stage-{}",
            cancelled_path.file_name().unwrap().to_str().unwrap(),
            cancelled_authority.ownership_token
        ));
        let original_stage_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(&cancelled_stage_path)
                .unwrap();
        assert_eq!(original_stage_identity, cancelled_stage);
        assert!(db
            .cancel_product_creation(cancelled_request, phoenix_time::utc_now())
            .await
            .unwrap());

        let (callback_tx, callback_rx) = tokio::sync::oneshot::channel();
        let mut callback_tx = Some(callback_tx);
        let db_for_cancelled_install = db.clone();
        let request_for_cancelled_install = cancelled_request.to_owned();
        let claim_for_cancelled_install = cancelled_claim.claim.clone();
        let authority_for_cancelled_install = cancelled_authority.clone();
        let stage_for_cancelled_install = cancelled_stage.clone();
        let authority_for_cancelled_install_call = cancelled_authority.clone();
        let parent_for_cancelled_install = cancelled_parent.to_path_buf();
        let receipts_for_cancelled_install = cancelled_receipts.clone();
        let cancelled_install = tokio::task::spawn_blocking(move || {
            let validation_authority = authority_for_cancelled_install_call.clone();
            let validation_parent = parent_for_cancelled_install.clone();
            let validation_stage = stage_for_cancelled_install.clone();
            let result = super::super::project_workspace_composition::install_with_receipts(
                &authority_for_cancelled_install_call,
                &parent_for_cancelled_install,
                &stage_for_cancelled_install,
                &receipts_for_cancelled_install,
                || {
                    let _ = callback_tx
                        .take()
                        .expect("authorization runs once")
                        .send(());
                    tokio::runtime::Handle::current()
                        .block_on(
                            db_for_cancelled_install.authorize_project_composition_install(
                                &request_for_cancelled_install,
                                &claim_for_cancelled_install,
                                &authority_for_cancelled_install,
                                &stage_for_cancelled_install,
                            ),
                        )
                        .map_err(|error| error.to_string())
                },
                || {
                    super::super::project_workspace_composition::validate_project_composition_link_inventory(
                        &validation_authority,
                        &validation_parent,
                        &validation_stage,
                        &receipts_for_cancelled_install,
                    )
                },
            );
            drop(cancelled_lock);
            result
        });
        callback_rx
            .await
            .expect("cancelled install must reach the real DB authorization callback");
        let cancelled_install_error = cancelled_install
            .await
            .expect("cancelled install worker must complete")
            .expect_err("revoked install authorization must prevent rename");
        assert!(!cancelled_install_error.is_empty());
        assert!(
            !cancelled_path.exists(),
            "revoked install must not rename the stage"
        );
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&cancelled_stage_path)
                .unwrap(),
            original_stage_identity,
            "revoked install preserves the original staged directory identity"
        );

        let request = "worker-project-request";
        let plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let workspace = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace)
            .await
            .unwrap();
        let workspace_path = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap());
        let parent = workspace_path.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&parent).unwrap();
        let parent_identity =
            super::super::project_workspace_composition::parent_identity(&parent).unwrap();
        let authority = db
            .establish_project_composition_authority(
                request,
                &claimed.job.product_conversation_id,
                &claimed.claim,
                &plan,
                "cancel-owner",
                &parent_identity,
            )
            .await
            .unwrap();
        let lock = super::super::project_workspace_composition::acquire_workspace_lock(
            &parent,
            &workspace_path,
        )
        .unwrap();
        let stage_identity =
            super::super::project_workspace_composition::prepare_stage(&authority, &parent)
                .unwrap();
        let stage_identity = db
            .claim_project_composition_stage(request, &claimed.claim, &authority, &stage_identity)
            .await
            .unwrap();

        let rendezvous = Arc::new(Barrier::new(2));
        let receipts = create_test_composition_links(
            db,
            claimed,
            &plan,
            &readiness,
            &authority,
            &stage_identity,
        )
        .await;

        let worker_rendezvous = Arc::clone(&rendezvous);
        let (authorized_tx, authorized_rx) = tokio::sync::oneshot::channel();
        let mut authorized_tx = Some(authorized_tx);
        let db_for_install = db.clone();
        let authority_for_install = authority.clone();
        let claim_for_install = claimed.claim.clone();
        let request_for_install = request.to_owned();
        let install_authority = authority.clone();
        let install_parent = parent.clone();
        let receipts_for_install = receipts.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let validation_authority = install_authority.clone();
            let validation_parent = install_parent.clone();
            let validation_stage = stage_identity.clone();
            let result = super::super::project_workspace_composition::install_with_receipts(
                &install_authority,
                &install_parent,
                &stage_identity,
                &receipts_for_install,
                || {
                    tokio::runtime::Handle::current()
                        .block_on(db_for_install.authorize_project_composition_install(
                            &request_for_install,
                            &claim_for_install,
                            &authority_for_install,
                            &stage_identity,
                        ))
                        .map_err(|error| error.to_string())?;
                    let _ = authorized_tx
                        .take()
                        .expect("authorization runs once")
                        .send(());
                    worker_rendezvous.wait();
                    Ok(())
                },
                || {
                    super::super::project_workspace_composition::validate_project_composition_link_inventory(
                        &validation_authority,
                        &validation_parent,
                        &validation_stage,
                        &receipts_for_install,
                    )
                },
            );
            drop(lock);
            result
        });

        authorized_rx
            .await
            .expect("install CAS committed before barrier");
        assert!(db
            .cancel_product_creation(request, phoenix_time::utc_now())
            .await
            .expect("cancellation mutation must complete while install is paused"));
        rendezvous.wait();
        worker.await.unwrap().unwrap();
        assert!(workspace_path.is_dir());
        assert!(db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .is_err());
        assert!(db
            .claim_product_creation(
                request,
                "after-cancel",
                "after-cancel-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .is_none());
        let cancelled_job = db.get_product_creation_job(request).await.unwrap().unwrap();
        assert!(cancelled_job.published_product_id.is_none());
        assert!(cancelled_job.published_conversation_id.is_none());

        let takeover_request = "takeover-request";
        crate::conversation_actions::accept_project_creation(
            db,
            takeover_request,
            "worker-project",
            &state.intent,
        )
        .await
        .unwrap();
        let old = db
            .claim_product_creation(
                takeover_request,
                "old-worker",
                "old-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let takeover_plan = db
            .load_or_create_project_workspace_plan(
                takeover_request,
                &old.claim,
                |capture, reserved| {
                    propose_project_workspace_paths_under(
                        capture,
                        old.job.product_conversation_id.as_str(),
                        reserved,
                        Some(manager.runtime_home()),
                    )
                    .map_err(crate::db::DbError::ProductCreationIntentInvalid)
                },
            )
            .await
            .unwrap();
        let takeover_workspace = db
            .claimed_project_workspace(takeover_request, &old.claim)
            .await
            .unwrap()
            .unwrap();
        let takeover_readiness =
            observe_complete_project_readiness(manager, &old, takeover_workspace)
                .await
                .unwrap();
        let takeover_path = PathBuf::from(takeover_plan.owned_workspace_path.as_deref().unwrap());
        let takeover_parent = takeover_path.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&takeover_parent).unwrap();
        let takeover_parent_identity =
            super::super::project_workspace_composition::parent_identity(&takeover_parent).unwrap();
        let takeover_authority = db
            .establish_project_composition_authority(
                takeover_request,
                &old.job.product_conversation_id,
                &old.claim,
                &takeover_plan,
                "takeover-owner",
                &takeover_parent_identity,
            )
            .await
            .unwrap();
        let takeover_lock = super::super::project_workspace_composition::acquire_workspace_lock(
            &takeover_parent,
            &takeover_path,
        )
        .unwrap();
        let takeover_stage = super::super::project_workspace_composition::prepare_stage(
            &takeover_authority,
            &takeover_parent,
        )
        .unwrap();
        let takeover_stage = db
            .claim_project_composition_stage(
                takeover_request,
                &old.claim,
                &takeover_authority,
                &takeover_stage,
            )
            .await
            .unwrap();
        let takeover_receipts = create_test_composition_links(
            db,
            &old,
            &takeover_plan,
            &takeover_readiness,
            &takeover_authority,
            &takeover_stage,
        )
        .await;
        let rendezvous = Arc::new(Barrier::new(2));
        let install_rendezvous = Arc::clone(&rendezvous);
        let (authorized_tx, authorized_rx) = tokio::sync::oneshot::channel();
        let mut authorized_tx = Some(authorized_tx);
        let db_for_install = db.clone();
        let authority_for_install = takeover_authority.clone();
        let claim_for_install = old.claim.clone();
        let request_for_install = takeover_request.to_owned();
        let stage_for_install = takeover_stage.clone();
        let install_authority = takeover_authority.clone();
        let install_parent = takeover_parent.clone();
        let receipts_for_install = takeover_receipts.clone();
        let takeover_worker = tokio::task::spawn_blocking(move || {
            let validation_authority = install_authority.clone();
            let validation_parent = install_parent.clone();
            let validation_stage = stage_for_install.clone();
            let result = super::super::project_workspace_composition::install_with_receipts(
                &install_authority,
                &install_parent,
                &stage_for_install,
                &receipts_for_install,
                || {
                    tokio::runtime::Handle::current()
                        .block_on(db_for_install.authorize_project_composition_install(
                            &request_for_install,
                            &claim_for_install,
                            &authority_for_install,
                            &stage_for_install,
                        ))
                        .map_err(|error| error.to_string())?;
                    let _ = authorized_tx
                        .take()
                        .expect("authorization runs once")
                        .send(());
                    install_rendezvous.wait();
                    Ok(())
                },
                || {
                    super::super::project_workspace_composition::validate_project_composition_link_inventory(
                        &validation_authority,
                        &validation_parent,
                        &validation_stage,
                        &receipts_for_install,
                    )
                },
            );
            drop(takeover_lock);
            result
        });
        authorized_rx
            .await
            .expect("install CAS commits before takeover");
        let successor_time = old.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(successor_time);
        let successor = db
            .claim_product_creation(
                takeover_request,
                "successor",
                "successor-token",
                successor_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(successor.claim.generation > old.claim.generation);
        let (lock_probe_tx, lock_probe_rx) = tokio::sync::oneshot::channel();
        let parent_for_successor = takeover_parent.clone();
        let destination_for_successor = takeover_path.clone();
        let db_for_successor = db.clone();
        let authority_for_successor = takeover_authority.clone();
        let request_for_successor = takeover_request.to_owned();
        let claim_for_successor = successor.claim.clone();
        let stage_for_successor = takeover_stage.clone();
        let install_authority = takeover_authority.clone();
        let receipts_for_successor = takeover_receipts.clone();
        let successor_worker = tokio::task::spawn_blocking(move || {
            let lock_was_held =
                super::super::project_workspace_composition::workspace_lock_is_held(
                    &parent_for_successor,
                    &destination_for_successor,
                )?;
            let _ = lock_probe_tx.send(lock_was_held);
            let lock = super::super::project_workspace_composition::acquire_workspace_lock(
                &parent_for_successor,
                &destination_for_successor,
            )?;
            let validation_authority = install_authority.clone();
            let validation_parent = parent_for_successor.clone();
            let validation_stage = stage_for_successor.clone();
            let result = super::super::project_workspace_composition::install_with_receipts(
                &install_authority,
                &parent_for_successor,
                &stage_for_successor,
                &receipts_for_successor,
                || {
                    tokio::runtime::Handle::current()
                        .block_on(db_for_successor.authorize_project_composition_install(
                            &request_for_successor,
                            &claim_for_successor,
                            &authority_for_successor,
                            &stage_for_successor,
                        ))
                        .map_err(|error| error.to_string())
                },
                || {
                    super::super::project_workspace_composition::validate_project_composition_link_inventory(
                        &validation_authority,
                        &validation_parent,
                        &validation_stage,
                        &receipts_for_successor,
                    )
                },
            );
            drop(lock);
            result
        });
        assert!(
            lock_probe_rx.await.expect("successor reaches lock probe"),
            "successor must encounter the same workspace-keyed effect lock held by the paused installer"
        );
        rendezvous.wait();
        takeover_worker.await.unwrap().unwrap();
        successor_worker
            .await
            .expect("successor reconciliation worker completes")
            .expect("successor reconciles the installed directory");
        assert!(takeover_path.is_dir());
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&takeover_path).unwrap(),
            takeover_stage,
            "successor recognizes the exact physical directory installed by its predecessor"
        );
        assert!(db
            .claimed_project_workspace(takeover_request, &old.claim)
            .await
            .is_err());
        assert!(db
            .claimed_project_workspace(takeover_request, &successor.claim)
            .await
            .unwrap()
            .is_some());
        let takeover_job = db
            .get_product_creation_job(takeover_request)
            .await
            .unwrap()
            .unwrap();
        assert!(takeover_job.published_product_id.is_none());
        assert!(takeover_job.published_conversation_id.is_none());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn admitted_private_link_records_exact_receipt_after_claim_revocation() {
        use tokio::sync::oneshot;

        let state = InternalProjectAcceptanceState::setup().await;
        let db = &state.db;
        let manager = &state.manager;
        let claimed = &state.claimed;
        let request = claimed.job.request_id.as_str();
        let plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let workspace = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace)
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap());
        let parent = destination.parent().unwrap().to_path_buf();
        let parent_identity =
            super::super::project_workspace_composition::parent_identity(&parent).unwrap();
        let authority = db
            .establish_project_composition_authority(
                request,
                &claimed.job.product_conversation_id,
                &claimed.claim,
                &plan,
                "link-admission-owner",
                &parent_identity,
            )
            .await
            .unwrap();
        let lock = super::super::project_workspace_composition::acquire_workspace_lock(
            &parent,
            &destination,
        )
        .unwrap();
        let stage_identity =
            super::super::project_workspace_composition::prepare_stage(&authority, &parent)
                .unwrap();
        let stage_identity = db
            .claim_project_composition_stage(request, &claimed.claim, &authority, &stage_identity)
            .await
            .unwrap();
        let mut entries = project_composition_link_entries(&plan, &readiness).unwrap();
        entries.truncate(1);
        let entry = entries[0].clone();
        let (after_cas_tx, after_cas_rx) = oneshot::channel();
        let (release_after_cas_tx, release_after_cas_rx) = oneshot::channel();
        let (before_receipt_tx, before_receipt_rx) = oneshot::channel();
        let (release_before_receipt_tx, release_before_receipt_rx) = oneshot::channel();
        let mut after_cas_tx = Some(after_cas_tx);
        let mut release_after_cas_rx = Some(release_after_cas_rx);
        let mut before_receipt_tx = Some(before_receipt_tx);
        let mut release_before_receipt_rx = Some(release_before_receipt_rx);
        let worker_db = db.clone();
        let worker_authority = authority.clone();
        let worker_claim = claimed.claim.clone();
        let worker_request = request.to_owned();
        let worker_stage = stage_identity.clone();
        let worker_entries = entries.clone();
        let worker_parent = parent.clone();
        let result = tokio::task::spawn_blocking(move || {
            let handle = tokio::runtime::Handle::current();
            let create =
                super::super::project_workspace_composition::create_project_composition_links_without_lock(
                    &worker_authority,
                    &worker_parent,
                    &worker_stage,
                    &worker_entries,
                    &[],
                    |ordinal| {
                        let permit = handle
                            .block_on(worker_db.admit_project_composition_link_creation(
                                &worker_request,
                                &worker_claim,
                                &worker_authority,
                                &worker_stage,
                                &[],
                                ordinal,
                                &worker_entries[ordinal].0,
                                &worker_entries[ordinal].1,
                            ))
                            .map_err(|error| error.to_string())?;
                        after_cas_tx
                            .take()
                            .expect("admission callback runs once")
                            .send(())
                            .map_err(|()| {
                                "test stopped before observing link admission".to_owned()
                            })?;
                        release_after_cas_rx
                            .take()
                            .expect("admission callback runs once")
                            .blocking_recv()
                            .map_err(|_| {
                                "test stopped before releasing link admission".to_owned()
                            })?;
                        Ok(permit)
                    },
                    |permit, receipt| {
                        before_receipt_tx
                            .take()
                            .expect("receipt callback runs once")
                            .send(())
                            .map_err(|()| {
                                "test stopped before observing receipt recording".to_owned()
                            })?;
                        release_before_receipt_rx
                            .take()
                            .expect("receipt callback runs once")
                            .blocking_recv()
                            .map_err(|_| {
                                "test stopped before releasing receipt recording".to_owned()
                            })?;
                        handle
                            .block_on(worker_db.record_project_composition_link_receipt(
                                &worker_request,
                                &worker_authority,
                                &worker_stage,
                                permit,
                                receipt,
                            ))
                            .map_err(|error| error.to_string())
                    },
                );
            drop(lock);
            create
        });

        after_cas_rx
            .await
            .expect("link admission callback pauses after its successful CAS");
        assert!(db
            .cancel_product_creation(request, phoenix_time::utc_now())
            .await
            .unwrap());
        release_after_cas_tx
            .send(())
            .expect("admission callback is waiting to continue");
        before_receipt_rx
            .await
            .expect("link creation reaches receipt recording after claim revocation");
        let stage_path = parent.join(format!(
            ".{}.stage-{}",
            destination.file_name().unwrap().to_string_lossy(),
            authority.ownership_token
        ));
        let link_path = stage_path.join(&entry.0);
        assert!(std::fs::symlink_metadata(&link_path)
            .expect("CAS winner creates the real private link before receipt")
            .file_type()
            .is_symlink());
        release_before_receipt_tx
            .send(())
            .expect("receipt callback is waiting to continue");
        let receipts = result
            .await
            .unwrap()
            .expect("admitted link's exact receipt remains recordable after claim revocation");
        assert_eq!(receipts.len(), 1);
        let authorization_consumed: i64 = sqlx::query_scalar(
            "SELECT consumed FROM project_workspace_composition_link_authorizations
             WHERE request_id = ?1 AND ordinal = 0",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            authorization_consumed, 1,
            "receipt persistence consumes the durable admission"
        );
        let persisted_receipt: (String, String, String, String, String, String) = sqlx::query_as(
            "SELECT entry_path, target_path, link_device, link_file, link_birth, authorization_token
             FROM project_workspace_composition_link_receipts
             WHERE request_id = ?1 AND ordinal = 0",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(persisted_receipt.0, entry.0);
        assert_eq!(persisted_receipt.1, entry.1);
        assert_eq!(persisted_receipt.2, receipts[0].link_identity.device);
        assert_eq!(persisted_receipt.3, receipts[0].link_identity.file);
        assert_eq!(persisted_receipt.4, receipts[0].link_identity.birth);
        assert!(!persisted_receipt.5.is_empty());
        assert_eq!(receipts[0].entry_path, entry.0);
        assert_eq!(receipts[0].target_path, entry.1);
        assert_eq!(
            std::fs::read_link(&link_path).unwrap(),
            PathBuf::from(&entry.1)
        );
        assert_eq!(
            super::super::project_workspace_composition::create_project_composition_links_without_lock::<()>(
                &authority,
                &parent,
                &stage_identity,
                &entries,
                &receipts,
                |_| Err(
                    "a complete one-root receipt prefix must not admit another link".to_owned()
                ),
                |(), _| Err(
                    "a complete one-root receipt prefix must not record another receipt".to_owned()
                ),
            )
            .unwrap(),
            receipts,
            "replaying the single root receipt preserves its persisted link identity"
        );
        assert!(
            stage_path.is_dir(),
            "link receipt remains in the private stage"
        );
        assert!(
            !destination.exists(),
            "link admission alone must not install the stage"
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn cancellation_before_link_admission_cas_prevents_private_link_effect() {
        let state = InternalProjectAcceptanceState::setup().await;
        let db = &state.db;
        let manager = &state.manager;
        let claimed = &state.claimed;
        let request = claimed.job.request_id.as_str();
        let plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let workspace = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace)
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap());
        let parent = destination.parent().unwrap().to_path_buf();
        let parent_identity =
            super::super::project_workspace_composition::parent_identity(&parent).unwrap();
        let authority = db
            .establish_project_composition_authority(
                request,
                &claimed.job.product_conversation_id,
                &claimed.claim,
                &plan,
                "pre-cas-cancel-owner",
                &parent_identity,
            )
            .await
            .unwrap();
        let _lock = super::super::project_workspace_composition::acquire_workspace_lock(
            &parent,
            &destination,
        )
        .unwrap();
        let stage_identity =
            super::super::project_workspace_composition::prepare_stage(&authority, &parent)
                .unwrap();
        let stage_identity = db
            .claim_project_composition_stage(request, &claimed.claim, &authority, &stage_identity)
            .await
            .unwrap();
        let mut entries = project_composition_link_entries(&plan, &readiness).unwrap();
        entries.truncate(1);
        let stage_path = parent.join(format!(
            ".{}.stage-{}",
            destination.file_name().unwrap().to_string_lossy(),
            authority.ownership_token
        ));
        let link_path = stage_path.join(&entries[0].0);

        // Cancellation wins while this worker is poised immediately before the admission CAS.
        assert!(db
            .cancel_product_creation(request, phoenix_time::utc_now())
            .await
            .unwrap());
        let worker_db = db.clone();
        let worker_request = request.to_owned();
        let worker_claim = claimed.claim.clone();
        let worker_authority = authority.clone();
        let worker_stage = stage_identity.clone();
        let worker_entries = entries.clone();
        let worker_parent = parent.clone();
        let result = tokio::task::spawn_blocking(move || {
            let handle = tokio::runtime::Handle::current();
            super::super::project_workspace_composition::create_project_composition_links_without_lock(
                &worker_authority,
                &worker_parent,
                &worker_stage,
                &worker_entries,
                &[],
                |ordinal| {
                    handle
                        .block_on(worker_db.admit_project_composition_link_creation(
                            &worker_request,
                            &worker_claim,
                            &worker_authority,
                            &worker_stage,
                            &[],
                            ordinal,
                            &worker_entries[ordinal].0,
                            &worker_entries[ordinal].1,
                        ))
                        .map_err(|error| error.to_string())
                },
                |_, _| Err("receipt callback must not run after denied admission".to_owned()),
            )
        })
        .await
        .unwrap();
        let error = result.expect_err("cancelled admission must fail before link creation");
        assert!(
            error.contains("claim"),
            "unexpected admission error: {error}"
        );
        assert!(
            std::fs::symlink_metadata(&link_path).is_err(),
            "failed pre-CAS admission must have no filesystem effect"
        );
        assert!(stage_path.is_dir());
        let authorization_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_workspace_composition_link_authorizations
             WHERE request_id = ?1",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            authorization_rows, 0,
            "denied admission stores no authorization"
        );
        let receipt_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_workspace_composition_link_receipts
             WHERE request_id = ?1",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(receipt_rows, 0, "denied admission stores no receipt");
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn successor_cannot_reissue_admitted_link_permit_without_receipt() {
        // Exercise the genuine crash window: admission succeeds and symlink creation succeeds,
        // but receipt persistence does not. The durable admission cannot be replayed by takeover.
        let state = InternalProjectAcceptanceState::setup().await;
        let db = &state.db;
        let manager = &state.manager;
        let claimed = &state.claimed;
        let request = claimed.job.request_id.as_str();
        let plan = db
            .load_or_create_project_workspace_plan(request, &claimed.claim, |capture, reserved| {
                propose_project_workspace_paths_under(
                    capture,
                    claimed.job.product_conversation_id.as_str(),
                    reserved,
                    Some(manager.runtime_home()),
                )
                .map_err(crate::db::DbError::ProductCreationIntentInvalid)
            })
            .await
            .unwrap();
        let workspace = db
            .claimed_project_workspace(request, &claimed.claim)
            .await
            .unwrap()
            .unwrap();
        let readiness = observe_complete_project_readiness(manager, claimed, workspace)
            .await
            .unwrap();
        let destination = PathBuf::from(plan.owned_workspace_path.as_deref().unwrap());
        let parent = destination.parent().unwrap().to_path_buf();
        let parent_identity =
            super::super::project_workspace_composition::parent_identity(&parent).unwrap();
        let authority = db
            .establish_project_composition_authority(
                request,
                &claimed.job.product_conversation_id,
                &claimed.claim,
                &plan,
                "missing-receipt-owner",
                &parent_identity,
            )
            .await
            .unwrap();
        let _lock = super::super::project_workspace_composition::acquire_workspace_lock(
            &parent,
            &destination,
        )
        .unwrap();
        let stage_identity =
            super::super::project_workspace_composition::prepare_stage(&authority, &parent)
                .unwrap();
        let stage_identity = db
            .claim_project_composition_stage(request, &claimed.claim, &authority, &stage_identity)
            .await
            .unwrap();
        let mut entries = project_composition_link_entries(&plan, &readiness).unwrap();
        entries.truncate(1);
        let stage_path = parent.join(format!(
            ".{}.stage-{}",
            destination.file_name().unwrap().to_string_lossy(),
            authority.ownership_token
        ));
        let link_path = stage_path.join(&entries[0].0);
        let permit = db
            .admit_project_composition_link_creation(
                request,
                &claimed.claim,
                &authority,
                &stage_identity,
                &[],
                0,
                &entries[0].0,
                &entries[0].1,
            )
            .await
            .unwrap();
        let mut permit = Some(permit);
        let interrupted =
            super::super::project_workspace_composition::create_project_composition_links_without_lock(
                &authority,
                &parent,
                &stage_identity,
                &entries,
                &[],
                |_| {
                    Ok(permit
                        .take()
                        .expect("single admitted link consumes its permit once"))
                },
                |_, _| Err("simulated process loss before receipt commit".to_owned()),
            );
        assert!(interrupted.is_err());
        assert!(std::fs::symlink_metadata(&link_path)
            .unwrap()
            .file_type()
            .is_symlink());
        let before_takeover = db
            .project_composition_link_receipts(request, &claimed.claim, &authority, &stage_identity)
            .await
            .unwrap();
        assert!(
            before_takeover.receipts().is_empty(),
            "the simulated process loss leaves no durable receipt"
        );
        let stored_authorization: (String, i64) = sqlx::query_as(
            "SELECT authorization_token, consumed
             FROM project_workspace_composition_link_authorizations
             WHERE request_id = ?1 AND ordinal = 0",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .expect("successful admission remains stored without a receipt");
        assert!(!stored_authorization.0.is_empty());
        assert_eq!(
            stored_authorization.1, 0,
            "no receipt means authorization remains unconsumed"
        );
        let successor_time = claimed.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(successor_time);
        let successor = db
            .claim_product_creation(
                request,
                "successor",
                "successor-token",
                successor_time,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let denied = db
            .admit_project_composition_link_creation(
                request,
                &successor.claim,
                &authority,
                &stage_identity,
                &[],
                0,
                &entries[0].0,
                &entries[0].1,
            )
            .await;
        let Err(refusal) = denied else {
            panic!("successor must not reissue the admitted link authorization");
        };
        assert_eq!(
            refusal.to_string(),
            "Invalid product creation intent: Project composition link authorization already exists; admission cannot be retried",
            "successor must receive the existing-authorization refusal"
        );
        let successor_receipts = db
            .project_composition_link_receipts(
                request,
                &successor.claim,
                &authority,
                &stage_identity,
            )
            .await
            .unwrap();
        assert!(
            successor_receipts.receipts().is_empty(),
            "successor sees no receipt and cannot adopt the filesystem link"
        );
        let mut authorization_called = false;
        let install = super::super::project_workspace_composition::install_with_receipts(
            &authority,
            &parent,
            &stage_identity,
            &[],
            || {
                authorization_called = true;
                Ok(())
            },
            || Ok(()),
        );
        assert!(
            install.is_err(),
            "unreceipted link inventory must prevent install/adoption"
        );
        assert!(
            !authorization_called,
            "inventory rejection must precede the install authorization callback"
        );
        assert!(super::super::project_workspace_composition::validate_project_composition_link_inventory(
            &authority, &parent, &stage_identity, &[],
        ).is_err(), "unreceipted link must prevent cleanup inventory authorization");
        assert!(link_path.is_symlink());
        assert!(!destination.exists());
    }

    #[tokio::test]
    async fn successor_worker_recovers_persisted_plan_before_git_materialization() {
        let state = InternalProjectAcceptanceState::setup().await;
        state
            .verify_workspace_plan_recovery_by_successor_worker()
            .await;
    }

    #[tokio::test]
    async fn internal_project_acceptance_reaches_claimed_worker_without_publication() {
        let state = InternalProjectAcceptanceState::setup().await;
        state.verify_publication_and_preflight_fences().await;
        state.verify_claim_takeover_fences().await;
        state.verify_unrelated_occupant_is_not_adopted().await;
        state.verify_worker_readiness_without_publication().await;
        state.verify_managed_root_ownership_and_replay().await;
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn fixture_tree_snapshot(root: &Path) -> Vec<(PathBuf, u32, u64, Vec<u8>)> {
        use std::os::unix::fs::MetadataExt;
        fn visit(root: &Path, relative: &Path, entries: &mut Vec<(PathBuf, u32, u64, Vec<u8>)>) {
            let path = root.join(relative);
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            let value = if metadata.is_file() {
                std::fs::read(&path).unwrap()
            } else if metadata.file_type().is_symlink() {
                use std::os::unix::ffi::OsStrExt;
                std::fs::read_link(&path)
                    .unwrap()
                    .as_os_str()
                    .as_bytes()
                    .to_vec()
            } else {
                assert!(metadata.is_dir());
                Vec::new()
            };
            entries.push((
                relative.to_path_buf(),
                metadata.mode(),
                metadata.ino(),
                value,
            ));
            if metadata.is_dir() {
                let mut children: Vec<_> = std::fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect();
                children.sort();
                for child in children {
                    visit(root, &relative.join(child), entries);
                }
            }
        }
        let mut entries = Vec::new();
        visit(root, Path::new(""), &mut entries);
        entries
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn isolated_publisher_rejects_unsupported_persisted_shapes_before_effects() {
        for state in [
            InternalProjectAcceptanceState::setup_all_shared().await,
            InternalProjectAcceptanceState::setup_single_root_without_parent().await,
        ] {
            let request = &state.claimed.job.request_id;
            let before = fixture_tree_snapshot(state.temp.path());
            let job_before = state
                .db
                .get_product_creation_job(request)
                .await
                .unwrap()
                .unwrap();
            let error = process_claimed_product_creation_with_test_handler(
                &state.manager,
                &state.claimed,
                &IsolatedMixedProjectPublication { sentinel: None },
            )
            .await
            .unwrap_err();
            assert!(error.contains("one managed Git root and one shared directory"));
            assert_eq!(fixture_tree_snapshot(state.temp.path()), before);
            assert!(state
                .db
                .get_product_creation_resource_reservations(request)
                .await
                .unwrap()
                .is_empty());
            for ordinal in 0..2 {
                assert!(state
                    .db
                    .claimed_project_root_pin(request, &state.claimed.claim, ordinal)
                    .await
                    .unwrap()
                    .is_none());
            }
            let plans: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM project_workspace_plans WHERE request_id = ?",
            )
            .bind(request)
            .fetch_one(state.db.pool())
            .await
            .unwrap();
            assert_eq!(plans, 0);
            let job_after = state
                .db
                .get_product_creation_job(request)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job_after.status, job_before.status);
            assert!(job_after.published_product_id.is_none());
            assert!(job_after.published_conversation_id.is_none());
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn accepted_project_publishes_after_blueprint_archive() {
        let state = InternalProjectAcceptanceState::setup_for_mixed_publication().await;
        assert!(state
            .db
            .archive_project_blueprint("worker-project")
            .await
            .unwrap());
        process_claimed_product_creation_with_test_handler(
            &state.manager,
            &state.claimed,
            &IsolatedMixedProjectPublication { sentinel: None },
        )
        .await
        .unwrap();
        let job = state
            .db
            .get_product_creation_job(&state.claimed.job.request_id)
            .await
            .unwrap()
            .unwrap();
        assert!(job.published_product_id.is_some());
        assert!(job.published_conversation_id.is_some());
        assert!(
            state
                .db
                .get_project_blueprint("worker-project")
                .await
                .unwrap()
                .unwrap()
                .archived
        );
    }

    #[derive(Clone, Copy)]
    enum MixedCloseCase {
        RefusalControl,
        SuccessorContinue,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Continue,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        BashAdmission,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        ReplacedAdmin,
    }

    #[tokio::test]
    async fn mixed_project_publication_reobserves_locked_witnesses_and_delivers() {
        Box::pin(mixed_project_publication_and_close(
            MixedCloseCase::RefusalControl,
        ))
        .await;
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn mixed_project_close_continues_after_checked_rename() {
        Box::pin(mixed_project_publication_and_close(
            MixedCloseCase::Continue,
        ))
        .await;
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn mixed_project_private_close_qualifies_bash_admission() {
        if !crate::tools::bash::native_launcher_available() {
            return;
        }
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(180),
            Box::pin(mixed_project_publication_and_close(
                MixedCloseCase::BashAdmission,
            )),
        )
        .await
        .expect("Bash admission qualification completes");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn successor_publishes_mixed_project_and_completes_close_retry() {
        Box::pin(mixed_project_publication_and_close(
            MixedCloseCase::SuccessorContinue,
        ))
        .await;
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn mixed_project_close_refuses_same_metadata_admin_replacement() {
        Box::pin(mixed_project_publication_and_close(
            MixedCloseCase::ReplacedAdmin,
        ))
        .await;
    }

    #[allow(clippy::too_many_lines)]
    async fn mixed_project_publication_and_close(close_case: MixedCloseCase) {
        let state = InternalProjectAcceptanceState::setup_for_mixed_publication().await;
        let InternalProjectAcceptanceState {
            db,
            manager,
            claimed,
            first,
            second,
            temp,
            ..
        } = &state;
        let request_id = &claimed.job.request_id;
        let unrelated = temp.path().join("unrelated-sentinel");
        let shared_identity =
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap();
        let shared_content = vec![
            (second.join("keep"), b"shared original".to_vec()),
            (unrelated.clone(), b"unrelated original".to_vec()),
        ];
        let successor_evidence = if matches!(close_case, MixedCloseCase::SuccessorContinue) {
            let accepted = db
                .claimed_project_workspace(request_id, &claimed.claim)
                .await
                .unwrap()
                .unwrap();
            let pins = resolve_project_root_pins(manager, claimed, &accepted)
                .await
                .unwrap();
            let plan = db
                .load_or_create_project_workspace_plan(
                    request_id,
                    &claimed.claim,
                    |capture, reserved| {
                        propose_project_workspace_paths_under(
                            capture,
                            claimed.job.product_conversation_id.as_str(),
                            reserved,
                            Some(manager.runtime_home()),
                        )
                        .map_err(crate::db::DbError::ProductCreationIntentInvalid)
                    },
                )
                .await
                .unwrap();
            assert_eq!(plan.roots.len(), accepted.roots.len());
            for (ordinal, (planned, intent)) in plan.roots.iter().zip(&accepted.roots).enumerate() {
                assert_eq!(planned.ordinal, i64::try_from(ordinal).unwrap());
                assert_eq!(&planned.intent, intent);
            }
            let destination =
                PathBuf::from(plan.roots[0].managed_checkout_path.as_deref().unwrap());
            let (pin, _) = pins[0].as_ref().unwrap();
            db.reserve_project_managed_root(crate::db::ReserveProjectManagedRoot {
                request_id,
                claim: &claimed.claim,
                ordinal: 0,
                repository: first.to_str().unwrap(),
                destination: destination.to_str().unwrap(),
                oid: pin,
                expected_token: None,
            })
            .await
            .unwrap()
            .unwrap();
            observe_ready_managed_project_root(ReadyManagedProjectRootInput {
                manager,
                claimed,
                workspace: &accepted,
                ordinal: 0,
                root: &accepted.roots[0],
                repository: first.to_str().unwrap(),
                pin: pins[0].as_ref().unwrap(),
                planned_checkout_path: destination.to_str().unwrap(),
            })
            .await
            .unwrap();
            let checkout_identity =
                crate::db::project_root_capture::DirectoryIdentity::observe(&destination).unwrap();
            let registration = test_registration_witness(first, &destination);
            let reservation = db
                .claimed_project_managed_reservation(request_id, &claimed.claim, 0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reservation.reservation.status, "present");
            let durable_pair = db
                .project_managed_presence_retry_target(request_id, 0, claimed.claim.generation)
                .await
                .unwrap()
                .expect("complete durable creation pair");
            assert_eq!(durable_pair.identity, checkout_identity);
            assert_eq!(durable_pair.registration.as_ref(), Some(&registration));
            let unpublished = db
                .get_product_creation_job(request_id)
                .await
                .unwrap()
                .unwrap();
            assert!(unpublished.published_product_id.is_none());
            assert!(unpublished.published_conversation_id.is_none());
            let successor_time = claimed.claim.lease_until + chrono::Duration::seconds(1);
            db.test_set_product_creation_now(successor_time);
            let successor = db
                .claim_product_creation(
                    request_id,
                    "successor-worker",
                    "successor-token",
                    successor_time,
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            assert!(successor.claim.generation > claimed.claim.generation);
            assert!(db
                .claimed_project_workspace(request_id, &claimed.claim)
                .await
                .is_err());
            assert!(db
                .product_creation_claim_is_live(request_id, &successor.claim, successor_time)
                .await
                .unwrap());
            let recovered = db
                .claimed_project_workspace(request_id, &successor.claim)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(recovered, accepted);
            let replay = db
                .load_or_create_project_workspace_plan(request_id, &successor.claim, |_, _| {
                    panic!("successor must reuse the accepted ordered plan")
                })
                .await
                .unwrap();
            assert_eq!(replay, plan);
            db.test_clear_product_creation_now();
            assert!(db
                .product_creation_claim_is_live(
                    request_id,
                    &successor.claim,
                    phoenix_time::utc_now()
                )
                .await
                .unwrap());
            Some((
                successor,
                destination,
                checkout_identity,
                registration,
                plan,
            ))
        } else {
            None
        };
        let active_claim = successor_evidence
            .as_ref()
            .map_or(claimed, |evidence| &evidence.0);
        process_claimed_product_creation_with_test_handler(
            manager,
            active_claim,
            &IsolatedMixedProjectPublication {
                sentinel: Some(unrelated),
            },
        )
        .await
        .unwrap();
        let delivered_job = db
            .get_product_creation_job(request_id)
            .await
            .unwrap()
            .unwrap();
        let published_conversation_id = delivered_job
            .published_conversation_id
            .as_deref()
            .expect("atomic Project publication records its product conversation");
        let persisted_conversation = db
            .get_conversation(published_conversation_id)
            .await
            .unwrap();
        assert!(persisted_conversation.project_id.is_none());
        let captured_project: String = sqlx::query_scalar(
            "SELECT project_id FROM product_creation_projects WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(captured_project, "worker-project");
        let legacy_project_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM projects WHERE id = ?1")
                .bind(&captured_project)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(legacy_project_count, 0);
        assert!(Path::new(&persisted_conversation.cwd).is_dir());
        let published_product = delivered_job
            .published_product_id
            .as_ref()
            .expect("publication has a product identity")
            .clone();
        let crate::db::RerunnableCloseLookup::Open(target) = db
            .rerunnable_close_target(&published_product)
            .await
            .unwrap()
        else {
            panic!("published Project must be open");
        };
        assert_eq!(published_product, active_claim.job.product_conversation_id);
        assert_eq!(target.latest_transcript_id, published_conversation_id);
        assert_eq!(target.participant_ids, [published_conversation_id]);
        let managed: Vec<_> = target
            .scopes
            .iter()
            .flat_map(|scope| scope.managed_roots.iter().map(move |root| (scope, root)))
            .collect();
        assert_eq!(
            managed.len(),
            1,
            "mixed Project has exactly one managed root"
        );
        let (managed_scope, (_, managed_root)) = managed[0];
        let managed_scope_id = managed_scope.scope.as_str().to_owned();
        let managed_checkout = PathBuf::from(&managed_root.destination);
        assert_eq!(
            persisted_conversation
                .attached_work_scope_id
                .as_ref()
                .unwrap()
                .as_str(),
            managed_scope_id
        );
        if let Some((_, destination, checkout_identity, registration, plan)) = &successor_evidence {
            assert_eq!(&managed_checkout, destination);
            assert_eq!(
                crate::db::project_root_capture::DirectoryIdentity::observe(destination).unwrap(),
                *checkout_identity
            );
            assert_eq!(test_registration_witness(first, destination), *registration);
            assert_eq!(
                persisted_conversation.cwd,
                *plan.owned_workspace_path.as_ref().unwrap()
            );
        }
        let publication_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM conversations WHERE product_conversation_id = ?1",
        )
        .bind(published_product.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(publication_count, 1);
        let lifecycle: String =
            sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                .bind(&managed_scope_id)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(lifecycle, "active");
        let registration_count = || {
            let listing =
                crate::git_ops::run_git(first, &["worktree", "list", "--porcelain", "-z"]).unwrap();
            listing
                .split('\0')
                .filter(|field| {
                    field
                        .strip_prefix("worktree ")
                        .is_some_and(|path| Path::new(path) == managed_checkout)
                })
                .count()
        };
        assert_eq!(registration_count(), 1);
        assert_eq!(delivered_job.status, "published");
        assert!(delivered_job.staging_repo_root.is_none());

        let mut events = manager
            .subscribe(published_conversation_id)
            .await
            .expect("subscribe to the published conversation runtime");
        if !db.message_exists(request_id).await.unwrap() {
            phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    if let SseEvent::Message { message, .. } = events
                        .recv()
                        .await
                        .expect("conversation event stream stays open")
                    {
                        if message.message_id == *request_id {
                            break;
                        }
                    }
                }
            })
            .await
            .expect("creation objective is persisted and broadcast");
        }
        assert!(db.message_exists(request_id).await.unwrap());
        let delivery_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM messages WHERE message_id = ?1 AND conversation_id = ?2",
        )
        .bind(request_id)
        .bind(published_conversation_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(delivery_count, 1);

        if matches!(close_case, MixedCloseCase::SuccessorContinue) {
            let replay = crate::conversation_actions::accept_project_creation(
                db,
                request_id,
                "worker-project",
                &state.intent,
            )
            .await
            .unwrap();
            let crate::db::ProductCreationAcceptOutcome::Replayed(replayed) = replay else {
                panic!("published creation request must replay");
            };
            assert_eq!(replayed.status, "published");
            assert_eq!(
                replayed.published_product_id.as_ref(),
                Some(&published_product)
            );
            assert_eq!(
                replayed.published_conversation_id.as_deref(),
                Some(published_conversation_id)
            );
            let recovered = db
                .read_public_product_creation_status(request_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(recovered.job.status, "published");
            assert!(matches!(
                recovered.publication,
                Some(crate::db::ProductCreationPublicationRead::Available { ref conversation_id, .. })
                    if conversation_id == published_conversation_id
            ));
            assert!(db
                .claim_product_creation(
                    request_id,
                    "replay-worker",
                    "replay-token",
                    active_claim.claim.lease_until + chrono::Duration::seconds(1),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .is_none());
            assert!(db
                .claim_next_product_creation_delivery(
                    "replay-delivery-worker",
                    "replay-delivery-token",
                    phoenix_time::utc_now() + chrono::Duration::days(1),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .is_none());
            assert_eq!(
                global_objective_artifact_counts(db, request_id).await,
                (1, 0)
            );
            let replay_publication_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM conversations WHERE product_conversation_id = ?1",
            )
            .bind(published_product.as_str())
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(replay_publication_count, 1);
            assert_eq!(registration_count(), 1);
        }

        let global_read = crate::api::global_read::GlobalReadService::new(
            db.clone(),
            Arc::new(db.fts_retriever()),
        );
        let read = global_read
            .read_conversation(&format!("@conv:{published_product}"), 0)
            .await
            .expect("published Project composition is openable through global conversation reads");
        assert!(
            read.contains("Please inspect the composed workspace and report its contents."),
            "global read includes the published user message, not merely its title: {read}"
        );
        let mut state_rx = manager
            .subscribe_state(published_conversation_id)
            .await
            .expect("observe the published conversation lifecycle");
        let mut app_state =
            crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db(db.clone());
        app_state.runtime = manager.clone();
        let response = tower::ServiceExt::oneshot(
            crate::api::handlers::create_router(app_state),
            axum::http::Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/conversations/{published_conversation_id}/cancel"
                ))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .expect("cancel request reaches the runtime");
        assert!(
            response.status().is_success(),
            "cancel: {}",
            response.status()
        );
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let conversation = db
                    .get_conversation(published_conversation_id)
                    .await
                    .unwrap();
                let active = db
                    .workflow_repository()
                    .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
                        published_conversation_id.to_string(),
                    ))
                    .await
                    .unwrap();
                if !conversation.state.is_busy() && active.is_none() {
                    break;
                }
                state_rx
                    .changed()
                    .await
                    .expect("runtime state stays observable");
            }
        })
        .await
        .expect("cancelled conversation reaches the Close readiness boundary");
        let shutdown_manager = manager.clone();
        let close_manager = manager.clone();
        let close_request_id = request_id.clone();
        let git_file = std::fs::read_to_string(managed_checkout.join(".git"))
            .expect("managed checkout has Git registration");
        let git_dir = Path::new(
            git_file
                .strip_prefix("gitdir: ")
                .expect("linked checkout .git file names its administrative directory")
                .trim(),
        );
        let admin_dir = if git_dir.is_absolute() {
            git_dir.to_path_buf()
        } else {
            managed_checkout.join(git_dir)
        };
        assert!(
            admin_dir.is_dir(),
            "managed checkout is Git-registered before Close"
        );
        let refused = close_manager
            .close_product_conversation("mixed-project-close-control", &published_product)
            .await
            .expect("normal Close inspects the project");
        assert!(matches!(
            refused,
            crate::runtime::close_simple::CloseResult::Blocked { .. }
        ));
        assert!(managed_checkout.exists() && admin_dir.exists());
        let outcomes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND message_id LIKE 'close-outcome:%'")
            .bind(published_conversation_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(outcomes, 0);
        let close_error = close_manager
            .close_product_conversation_fixture(
                "mixed-project-close-test",
                &published_product,
                &state.temp,
            )
            .await
            .expect_err("fixture refuses without scope exclusion");
        assert!(format!("{close_error:?}").contains("fixture scope exclusion is not established"));
        assert!(managed_checkout.is_dir() && admin_dir.is_dir());
        assert_eq!(registration_count(), 1);
        assert!(matches!(
            db.rerunnable_close_target(&published_product)
                .await
                .unwrap(),
            crate::db::RerunnableCloseLookup::Open(_)
        ));
        let lifecycle: String =
            sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                .bind(&managed_scope_id)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(lifecycle, "active");
        let outcomes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND message_id LIKE 'close-outcome:%'")
            .bind(published_conversation_id).fetch_one(db.pool()).await.unwrap();
        assert_eq!(outcomes, 0);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if !matches!(close_case, MixedCloseCase::RefusalControl) {
            let mut guard_name = std::ffi::OsString::from(".");
            guard_name.push(managed_checkout.file_name().unwrap());
            guard_name.push(".closing");
            let guard = managed_checkout.with_file_name(guard_name);
            let (seal, qualification) = if matches!(close_case, MixedCloseCase::BashAdmission) {
                use phoenix_core::work_scope::ResourceScopeKey;
                use phoenix_tools::Tool;
                use tokio::sync::Semaphore;

                let semaphore = || Arc::new(Semaphore::new(0));
                let checkpoints = crate::runtime::close_simple::FixtureBashCheckpoints {
                    before_effect: semaphore(),
                    release_effect: semaphore(),
                    before_finalizer: semaphore(),
                    release_finalizer: semaphore(),
                };
                let probe = phoenix_tools::bash::BashAdmissionProbe {
                    scope: ResourceScopeKey::Work(managed_scope.scope.clone()),
                    reserved: semaphore(),
                    release: semaphore(),
                    sealed: semaphore(),
                };
                close_manager
                    .bash_handles()
                    .set_admission_probe(probe.clone());
                let context = phoenix_tools::ToolContext::new(
                    tokio_util::sync::CancellationToken::new(),
                    published_conversation_id.to_string(),
                    managed_checkout.clone(),
                    close_manager.browser_sessions().clone(),
                    close_manager.bash_handles().clone(),
                    Arc::new(phoenix_llm::ModelRegistry::new_empty()),
                    phoenix_terminal::ActiveTerminals::new(),
                    close_manager.tmux_registry().clone(),
                    Some(managed_checkout.clone()),
                    managed_scope.scope.clone(),
                );
                let first_context = context.clone();
                let first = tokio::spawn(async move {
                    phoenix_tools::bash::BashTool.run(
                        serde_json::json!({"op":"run", "cmd":"printf qualification-bash", "wait_seconds":30}),
                        first_context,
                    ).await
                });
                probe.reserved.acquire().await.unwrap().forget();
                let effect = async {
                    let seal = close_manager
                        .fixture_acquire_bash_seal(db, &published_product)
                        .await?;
                    close_manager
                        .fixture_qualify_bash_managed_close(
                            db,
                            &published_product,
                            temp,
                            false,
                            &seal,
                            &checkpoints,
                        )
                        .await?;
                    Ok::<_, String>(seal)
                };
                let exercise = async {
                    probe.sealed.acquire().await.unwrap().forget();
                    assert!(checkpoints.before_effect.try_acquire().is_err());
                    assert!(managed_checkout.is_dir() && admin_dir.is_dir() && !guard.exists());
                    let late = phoenix_tools::bash::BashTool
                        .run(
                            serde_json::json!({"op":"run", "cmd":"true", "wait_seconds":30}),
                            context.clone(),
                        )
                        .await;
                    assert!(
                        late.output().contains("bash launch admission is closed"),
                        "{}",
                        late.output()
                    );
                    probe.release.add_permits(1);
                    let first = first.await.unwrap();
                    assert!(
                        first.output().contains("qualification-bash"),
                        "{}",
                        first.output()
                    );
                    checkpoints.before_effect.acquire().await.unwrap().forget();
                    let late = phoenix_tools::bash::BashTool
                        .run(
                            serde_json::json!({"op":"run", "cmd":"true", "wait_seconds":30}),
                            context.clone(),
                        )
                        .await;
                    assert!(
                        late.output().contains("bash launch admission is closed"),
                        "{}",
                        late.output()
                    );
                    assert!(managed_checkout.is_dir() && admin_dir.is_dir() && !guard.exists());
                    checkpoints.release_effect.add_permits(1);
                    Ok::<(), String>(())
                };
                let result = tokio::try_join!(effect, exercise);
                if result.is_err() {
                    probe.release.add_permits(1);
                }
                let (seal, ()) = result.expect("checked rename reaches the interruption boundary");
                (seal, Some((checkpoints, context)))
            } else {
                let seal: crate::runtime::close_simple::FixtureBashSeal = close_manager
                    .fixture_acquire_bash_seal(db, &published_product)
                    .await
                    .expect("fixture acquires Bash admission");
                close_manager
                    .fixture_interrupt_managed_close(db, &published_product, temp, &seal)
                    .await
                    .expect("checked rename reaches the interruption boundary");
                (seal, None)
            };
            assert!(!managed_checkout.exists());
            assert!(guard.is_dir() && admin_dir.is_dir());
            assert!(matches!(
                db.rerunnable_close_target(&published_product)
                    .await
                    .unwrap(),
                crate::db::RerunnableCloseLookup::Open(_)
            ));

            if let Some((_, context)) = &qualification {
                use phoenix_tools::Tool;
                let late = phoenix_tools::bash::BashTool
                    .run(
                        serde_json::json!({"op":"run", "cmd":"true", "wait_seconds":30}),
                        context.clone(),
                    )
                    .await;
                assert!(
                    late.output().contains("bash launch admission is closed"),
                    "{}",
                    late.output()
                );
            }

            if matches!(close_case, MixedCloseCase::ReplacedAdmin) {
                let displaced = admin_dir.with_file_name("displaced-admin");
                let original_identity =
                    crate::db::project_root_capture::DirectoryIdentity::observe(&admin_dir)
                        .unwrap();
                let original_permissions = std::fs::metadata(&admin_dir).unwrap().permissions();
                std::fs::rename(&admin_dir, &displaced).unwrap();
                let copied = std::process::Command::new("cp")
                    .args(["-pR"])
                    .arg(&displaced)
                    .arg(&admin_dir)
                    .status()
                    .expect("copy administrative directory");
                assert!(copied.success());
                assert_eq!(
                    std::fs::metadata(&admin_dir).unwrap().permissions(),
                    original_permissions
                );
                assert_ne!(
                    crate::db::project_root_capture::DirectoryIdentity::observe(&admin_dir)
                        .unwrap(),
                    original_identity
                );
                for name in [
                    "HEAD",
                    "gitdir",
                    "commondir",
                    "phoenix-product-creation-owner",
                ] {
                    assert_eq!(
                        std::fs::read(admin_dir.join(name)).unwrap(),
                        std::fs::read(displaced.join(name)).unwrap()
                    );
                }
                let guard_before = fixture_tree_snapshot(&guard);
                let replacement_before = fixture_tree_snapshot(&admin_dir);
                let displaced_before = fixture_tree_snapshot(&displaced);
                let without_inode = |entries: &[(PathBuf, u32, u64, Vec<u8>)]| {
                    entries
                        .iter()
                        .map(|(path, mode, _, value)| (path.clone(), *mode, value.clone()))
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    without_inode(&replacement_before),
                    without_inode(&displaced_before)
                );
                let guard_identity =
                    crate::db::project_root_capture::DirectoryIdentity::observe(&guard).unwrap();
                let replacement_identity =
                    crate::db::project_root_capture::DirectoryIdentity::observe(&admin_dir)
                        .unwrap();
                let error = close_manager
                    .fixture_continue_managed_close(db, &published_product, temp, &seal)
                    .await
                    .expect_err("replacement must be refused");
                assert!(
                    error.contains("administrative directory identity differs from durable pair"),
                    "unexpected refusal: {error}"
                );
                let key =
                    phoenix_core::work_scope::ResourceScopeKey::Work(managed_scope.scope.clone());
                assert!(matches!(
                    close_manager
                        .bash_handles()
                        .reserve_spawn_for_controller(&key, &key)
                        .await,
                    Err(phoenix_tools::bash::BashHandleError::SpawnFenced)
                ));
                assert!(!managed_checkout.exists());
                assert_eq!(fixture_tree_snapshot(&guard), guard_before);
                assert_eq!(fixture_tree_snapshot(&admin_dir), replacement_before);
                assert_eq!(fixture_tree_snapshot(&displaced), displaced_before);
                assert_eq!(
                    crate::db::project_root_capture::DirectoryIdentity::observe(&guard).unwrap(),
                    guard_identity
                );
                assert_eq!(
                    crate::db::project_root_capture::DirectoryIdentity::observe(&admin_dir)
                        .unwrap(),
                    replacement_identity
                );
                assert_eq!(
                    crate::db::project_root_capture::DirectoryIdentity::observe(&displaced)
                        .unwrap(),
                    original_identity
                );
                for name in [
                    "HEAD",
                    "gitdir",
                    "commondir",
                    "phoenix-product-creation-owner",
                ] {
                    assert_eq!(
                        std::fs::read(admin_dir.join(name)).unwrap(),
                        std::fs::read(displaced.join(name)).unwrap()
                    );
                }
                assert!(matches!(
                    db.rerunnable_close_target(&published_product)
                        .await
                        .unwrap(),
                    crate::db::RerunnableCloseLookup::Open(_)
                ));
                let lifecycle: String =
                    sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                        .bind(&managed_scope_id)
                        .fetch_one(db.pool())
                        .await
                        .unwrap();
                assert_eq!(lifecycle, "active");
                let outcomes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND message_id LIKE 'close-outcome:%'").bind(published_conversation_id).fetch_one(db.pool()).await.unwrap();
                assert_eq!(outcomes, 0);
            } else {
                if let Some((checkpoints, context)) = qualification {
                    use phoenix_tools::Tool;
                    let effect = close_manager.fixture_qualify_bash_managed_close(
                        db,
                        &published_product,
                        temp,
                        true,
                        &seal,
                        &checkpoints,
                    );
                    let exercise = async {
                        checkpoints.before_effect.acquire().await.unwrap().forget();
                        let late = phoenix_tools::bash::BashTool
                            .run(
                                serde_json::json!({"op":"run", "cmd":"true", "wait_seconds":30}),
                                context.clone(),
                            )
                            .await;
                        assert!(
                            late.output().contains("bash launch admission is closed"),
                            "{}",
                            late.output()
                        );
                        assert!(guard.is_dir() && admin_dir.is_dir());
                        checkpoints.release_effect.add_permits(1);
                        checkpoints
                            .before_finalizer
                            .acquire()
                            .await
                            .unwrap()
                            .forget();
                        let late = phoenix_tools::bash::BashTool
                            .run(
                                serde_json::json!({"op":"run", "cmd":"true", "wait_seconds":30}),
                                context.clone(),
                            )
                            .await;
                        assert!(
                            late.output().contains("bash launch admission is closed"),
                            "{}",
                            late.output()
                        );
                        assert!(matches!(
                            db.rerunnable_close_target(&published_product)
                                .await
                                .unwrap(),
                            crate::db::RerunnableCloseLookup::Open(_)
                        ));
                        checkpoints.release_finalizer.add_permits(1);
                        Ok::<(), String>(())
                    };
                    tokio::try_join!(effect, exercise).expect("reobserved pair completes Close");
                } else {
                    close_manager
                        .fixture_continue_managed_close(db, &published_product, temp, &seal)
                        .await
                        .expect("reobserved pair completes Close");
                }
                assert!(!managed_checkout.exists() && !guard.exists() && !admin_dir.exists());
                assert_eq!(registration_count(), 0);
                assert!(matches!(
                    db.rerunnable_close_target(&published_product)
                        .await
                        .unwrap(),
                    crate::db::RerunnableCloseLookup::History
                ));
                let lifecycle: String =
                    sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                        .bind(&managed_scope_id)
                        .fetch_one(db.pool())
                        .await
                        .unwrap();
                assert_eq!(lifecycle, "retired");
                let outcomes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND message_id LIKE 'close-outcome:%'").bind(published_conversation_id).fetch_one(db.pool()).await.unwrap();
                assert_eq!(outcomes, 1);
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = close_case;
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(second).unwrap(),
            shared_identity
        );
        for (path, expected) in shared_content {
            assert_eq!(
                std::fs::read(path).expect("Close preserves shared and unrelated content"),
                expected
            );
        }
        assert_eq!(
            close_manager
                .db()
                .get_product_creation_job(&close_request_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "published",
            "Project publication remains registered after Close"
        );
        drop(close_manager);
        drop(state);
        stop_test_creation_worker(shutdown_manager).await;
    }

    #[tokio::test]
    async fn direct_product_creation_advances_noop_phases_in_sequence() {
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        sqlx::raw_sql(
            "CREATE TABLE observed_creation_stages (stage TEXT NOT NULL);
             CREATE TRIGGER observe_creation_stage AFTER UPDATE OF provisioning_stage
             ON product_creation_jobs WHEN NEW.provisioning_stage <> OLD.provisioning_stage
             BEGIN
                 INSERT INTO observed_creation_stages VALUES (NEW.provisioning_stage);
             END;",
        )
        .execute(db.pool())
        .await
        .unwrap();
        db.accept_product_creation(
            "direct-stages",
            &ProductCreationIntent {
                access_plan: None,
                origin: phoenix_db::ProductCreationOrigin::UserApi,
                cwd: cwd.to_string_lossy().into_owned(),
                objective: "inspect".to_string(),
                model: None,
                effort: None,
                llm_language: LlmLanguage::Caveman,
                images: Vec::new(),
                workspace: crate::db::ProductCreationWorkspace::default(),
            },
        )
        .await
        .unwrap();
        let claimed = db
            .claim_product_creation(
                "direct-stages",
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let _delivery_result = process_claimed_product_creation(&manager, &claimed).await;
        let stages: Vec<String> =
            sqlx::query_scalar("SELECT stage FROM observed_creation_stages ORDER BY rowid")
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert!(
            stages.starts_with(&[
                "resolve_repository".to_string(),
                "resolve_starting_pin".to_string(),
                "materialize_worktree".to_string(),
                "finalize_attachments".to_string(),
                "commit_metadata".to_string(),
                "bootstrap_initial_turn".to_string(),
            ]),
            "{stages:?}"
        );
        let job = db
            .get_product_creation_job("direct-stages")
            .await
            .unwrap()
            .unwrap();
        let conversation = db
            .get_conversation(job.published_conversation_id.as_ref().unwrap())
            .await
            .unwrap();
        assert_eq!(conversation.conv_mode, ConvMode::Direct);
        assert!(job.stage_updated_at >= claimed.job.stage_updated_at);
    }

    #[tokio::test]
    async fn scheduler_discovers_accepted_job_without_request_wake() {
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        manager.start_creation_worker().await.unwrap();
        let (idle_tx, idle_rx) = tokio::sync::oneshot::channel();
        *manager.creation_worker_idle_signal.lock().unwrap() = Some(idle_tx);
        phoenix_time::timer::timeout(Duration::from_secs(5), idle_rx)
            .await
            .expect("worker must finish draining and poll its no-deadline wait")
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let unusable_cwd = directory.path().join("not-a-directory");
        std::fs::write(&unusable_cwd, "occupied").unwrap();
        db.accept_product_creation(
            "no-request-wake",
            &ProductCreationIntent {
                access_plan: None,
                origin: phoenix_db::ProductCreationOrigin::UserApi,
                cwd: unusable_cwd.to_string_lossy().into_owned(),
                objective: "inspect".to_string(),
                model: None,
                effort: None,
                llm_language: LlmLanguage::Caveman,
                images: Vec::new(),
                workspace: crate::db::ProductCreationWorkspace::default(),
            },
        )
        .await
        .unwrap();
        let observed = phoenix_time::timer::timeout(Duration::from_secs(5), async {
            loop {
                let job = db
                    .get_product_creation_job("no-request-wake")
                    .await
                    .unwrap()
                    .unwrap();
                if job.status == "retry_scheduled" || job.status == "failed" {
                    break job;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        stop_test_creation_worker(manager).await;
        let observed = observed.expect("scheduler must discover a committed row without a wake");
        assert!(observed.claim_generation > 0);
        assert!(observed.published_conversation_id.is_none());
        assert_eq!(
            observed.provisioning_stage,
            phoenix_db::ProductCreationProvisioningStage::ValidateIntent
        );
    }

    #[tokio::test]
    async fn scheduler_recovers_expired_product_claim_without_another_request() {
        let db = Database::open_in_memory().await.unwrap();
        let directory = tempfile::tempdir().unwrap();
        let unusable_cwd = directory.path().join("not-a-directory");
        std::fs::write(&unusable_cwd, "occupied").unwrap();
        db.accept_product_creation(
            "expired-product-claim",
            &ProductCreationIntent {
                access_plan: None,
                origin: phoenix_db::ProductCreationOrigin::UserApi,
                cwd: unusable_cwd.to_string_lossy().into_owned(),
                objective: "inspect".to_string(),
                model: None,
                effort: None,
                llm_language: LlmLanguage::Caveman,
                images: Vec::new(),
                workspace: crate::db::ProductCreationWorkspace::default(),
            },
        )
        .await
        .unwrap();
        let expired = db
            .claim_product_creation(
                "expired-product-claim",
                "lost-worker",
                "lost-token",
                phoenix_time::utc_now() - chrono::Duration::seconds(60),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        let manager = test_runtime_manager(db.clone());
        manager.start_creation_worker().await.unwrap();
        let observed = phoenix_time::timer::timeout(Duration::from_secs(5), async {
            loop {
                let job = db
                    .get_product_creation_job("expired-product-claim")
                    .await
                    .unwrap()
                    .unwrap();
                if job.status == "retry_scheduled" || job.status == "failed" {
                    break job;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        stop_test_creation_worker(manager).await;
        let observed = observed.expect("scheduler must replace the expired generation");
        assert!(observed.claim_generation > expired.claim.generation);
        assert!(observed.published_conversation_id.is_none());
    }

    async fn seed_retry_identity_delivery(
        db: &Database,
        cwd: &str,
        request_id: &str,
        conversation_id: &str,
        objective: &str,
    ) -> (
        ProductCreationIntent,
        phoenix_core::domain::close::ProductConversationId,
        chrono::DateTime<chrono::Utc>,
    ) {
        let intent = ProductCreationIntent {
            access_plan: None,
            origin: phoenix_db::ProductCreationOrigin::UserApi,
            cwd: cwd.to_string(),
            objective: objective.to_string(),
            model: None,
            effort: None,
            images: Vec::new(),
            llm_language: LlmLanguage::Caveman,
            workspace: crate::db::ProductCreationWorkspace::default(),
        };
        db.accept_product_creation(request_id, &intent)
            .await
            .unwrap();
        let provisioning = db
            .claim_product_creation(
                request_id,
                "provisioner",
                "provision-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted_product_id = provisioning.job.product_conversation_id.clone();
        let publish_claim_lease_until = provisioning.claim.lease_until;
        let conversation =
            stale_delivery_conversation(conversation_id, &accepted_product_id, &intent.cwd);
        advance_product_metadata_for_test(db, &provisioning).await;
        assert!(db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: request_id.to_string(),
                claim: provisioning.claim,
                conversation,
                authority_kind: AuthorityKind::Direct,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: intent.cwd.clone(),
                },
                git_publication: None,
            })
            .await
            .unwrap());
        (intent, accepted_product_id, publish_claim_lease_until)
    }

    async fn seed_live_delivery(
        db: &Database,
        cwd: &Path,
        request_id: &str,
        conversation_id: &str,
    ) -> crate::db::ClaimedProductCreationJob {
        seed_retry_identity_delivery(
            db,
            cwd.to_str().unwrap(),
            request_id,
            conversation_id,
            "deliver objective",
        )
        .await;
        let job = db
            .get_product_creation_job(request_id)
            .await
            .unwrap()
            .unwrap();
        crate::db::ClaimedProductCreationJob {
            claim: crate::db::ProductCreationClaim {
                worker_id: job.claim_worker_id.clone().unwrap(),
                token: job.claim_token.clone().unwrap(),
                generation: job.claim_generation,
                lease_until: job.claim_lease_until.unwrap(),
            },
            job,
        }
    }

    #[tokio::test]
    async fn delivery_claim_renewal_preserves_identity_and_expiry_fences() {
        let db = Database::open_in_memory().await.unwrap();
        let directory = tempfile::tempdir().unwrap();
        let delivery =
            seed_live_delivery(&db, directory.path(), "renew-delivery", "renew-root").await;
        let now = phoenix_time::utc_now();
        assert!(db
            .renew_product_creation_claim(
                "renew-delivery",
                &delivery.claim,
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap());
        for wrong_field in 0..3 {
            let mut stale = delivery.claim.clone();
            match wrong_field {
                0 => stale.generation += 1,
                1 => stale.worker_id.push_str("-wrong"),
                _ => stale.token.push_str("-wrong"),
            }
            assert!(!db
                .renew_product_creation_claim(
                    "renew-delivery",
                    &stale,
                    now + chrono::Duration::seconds(1),
                    chrono::Duration::seconds(30),
                )
                .await
                .unwrap());
        }
        let expiry = db
            .get_product_creation_job("renew-delivery")
            .await
            .unwrap()
            .unwrap()
            .claim_lease_until
            .unwrap();
        assert_eq!(
            expiry.timestamp_micros(),
            (now + chrono::Duration::seconds(30)).timestamp_micros()
        );
        assert!(!db
            .renew_product_creation_claim(
                "renew-delivery",
                &delivery.claim,
                expiry,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap());
        let replacement = db
            .claim_next_product_creation_delivery(
                "replacement",
                "new-token",
                expiry,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(replacement.claim.generation > delivery.claim.generation);
        assert!(!db
            .renew_product_creation_claim(
                "renew-delivery",
                &delivery.claim,
                expiry,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap());
        assert!(db
            .renew_product_creation_claim(
                "renew-delivery",
                &replacement.claim,
                expiry + chrono::Duration::seconds(1),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap());
        assert!(db
            .schedule_product_creation_delivery_retry(
                "renew-delivery",
                &replacement.claim,
                "retry",
                expiry + chrono::Duration::seconds(2),
            )
            .await
            .unwrap());
        assert!(!db
            .renew_product_creation_claim(
                "renew-delivery",
                &replacement.claim,
                expiry + chrono::Duration::seconds(3),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap());
    }

    struct ControlledClaimGuard {
        db: Database,
        now: chrono::DateTime<chrono::Utc>,
        heartbeats: tokio::sync::mpsc::UnboundedSender<()>,
        renewals: tokio::sync::mpsc::UnboundedReceiver<chrono::DateTime<chrono::Utc>>,
    }

    impl ControlledClaimGuard {
        fn install(
            manager: &RuntimeManager,
            delivery: &crate::db::ClaimedProductCreationJob,
        ) -> Self {
            let (heartbeats, ticks) = tokio::sync::mpsc::unbounded_channel();
            let (renewed, renewals) = tokio::sync::mpsc::unbounded_channel();
            let db = manager.db().clone();
            let now = delivery.job.updated_at;
            db.test_set_product_creation_now(now);
            *manager.product_creation_claim_guard_policy.lock().unwrap() = Some(ClaimGuardPolicy {
                heartbeats: Arc::new(tokio::sync::Mutex::new(ticks)),
                renewed,
            });
            Self {
                db,
                now,
                heartbeats,
                renewals,
            }
        }

        fn heartbeat_after(&mut self, elapsed: chrono::Duration) {
            self.now += elapsed;
            self.db.test_set_product_creation_now(self.now);
            self.heartbeats.send(()).unwrap();
        }

        async fn observe_renewal(&mut self) {
            let renewed_at =
                phoenix_time::timer::timeout(Duration::from_secs(5), self.renewals.recv())
                    .await
                    .expect("claim guard did not acknowledge the controlled heartbeat")
                    .expect("claim guard renewal channel closed");
            assert_eq!(renewed_at, self.now);
        }

        async fn renew_after(&mut self, elapsed: chrono::Duration) {
            self.heartbeat_after(elapsed);
            self.observe_renewal().await;
        }
    }

    #[derive(Clone, Copy)]
    enum EnqueueLease {
        Renewed,
        MissingExtension,
        ExactExpiry,
    }

    #[tokio::test]
    async fn slow_delivery_keeps_claim_live_through_enqueue() {
        slow_delivery_enqueue_fence(EnqueueLease::Renewed).await;
    }

    #[tokio::test]
    async fn slow_delivery_enqueue_rejects_missing_lease_extension() {
        slow_delivery_enqueue_fence(EnqueueLease::MissingExtension).await;
    }

    #[tokio::test]
    async fn slow_delivery_enqueue_rejects_exact_expiry() {
        slow_delivery_enqueue_fence(EnqueueLease::ExactExpiry).await;
    }

    #[allow(clippy::too_many_lines)]
    async fn slow_delivery_enqueue_fence(lease: EnqueueLease) {
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        let directory = tempfile::tempdir().unwrap();
        let delivery =
            seed_live_delivery(&db, directory.path(), "slow-delivery", "slow-root").await;
        let mut clock = ControlledClaimGuard::install(&manager, &delivery);
        let first_lease = clock.now + chrono::Duration::seconds(30);
        let enqueue = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .steering_enqueue_handle_barriers
            .lock()
            .await
            .insert("slow-root".to_string(), Arc::clone(&enqueue));
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { deliver_product_creation_objective(&manager, &delivery).await }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), enqueue.wait())
            .await
            .expect("delivery must reach the real enqueue barrier");
        clock.observe_renewal().await;
        assert_eq!(
            global_objective_artifact_counts(&db, "slow-delivery").await,
            (0, 0)
        );
        for _ in 0..4 {
            clock.renew_after(chrono::Duration::seconds(10)).await;
            let current = product_creation_job(&db, "slow-delivery").await;
            assert_eq!(
                current.claim_lease_until.unwrap(),
                clock.now + chrono::Duration::seconds(30),
                "a renewal acknowledgement must correspond to a persisted lease extension"
            );
        }
        let current = db
            .get_product_creation_job("slow-delivery")
            .await
            .unwrap()
            .unwrap();
        assert!(clock.now > first_lease);
        assert!(current.claim_lease_until.unwrap() > clock.now);
        assert!(current.claim_lease_until.unwrap() > first_lease);
        assert_eq!(current.status, "delivery_pending");
        assert!(!worker.is_finished());
        assert!(db
            .claim_next_product_creation_delivery(
                "competitor",
                "competitor-token",
                clock.now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .is_none());
        let refused_expiry = match lease {
            EnqueueLease::Renewed => None,
            EnqueueLease::MissingExtension => Some(first_lease),
            EnqueueLease::ExactExpiry => Some(clock.now),
        };
        if let Some(expiry) = refused_expiry {
            sqlx::query(
                "UPDATE product_creation_jobs SET claim_lease_until_unix_micros = ?1
                 WHERE request_id = 'slow-delivery'",
            )
            .bind(expiry.timestamp_micros())
            .execute(db.pool())
            .await
            .unwrap();
        }
        enqueue.wait().await;
        let result = phoenix_time::timer::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap();
        if refused_expiry.is_some() {
            assert!(result.unwrap_err().contains("claim"));
            assert_eq!(
                global_objective_artifact_counts(&db, "slow-delivery").await,
                (0, 0)
            );
            let refused = product_creation_job(&db, "slow-delivery").await;
            assert_eq!(refused.status, "delivery_pending");
            assert_eq!(refused.claim_lease_until, refused_expiry);
            assert!(db
                .get_steering_acceptance_fingerprint("slow-root", "slow-delivery")
                .await
                .unwrap()
                .is_none());
            assert!(db.get_conversation("slow-root").await.unwrap().archived);
            return;
        }
        result.unwrap();
        let completed = db
            .get_product_creation_job("slow-delivery")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(completed.status, "published");
        assert_eq!(completed.updated_at, clock.now);
        assert_eq!(completed.stage_updated_at, clock.now);
        assert_eq!(
            completed.provisioning_stage,
            phoenix_db::ProductCreationProvisioningStage::FinalizePublication
        );
        let (committed, queued) = global_objective_artifact_counts(&db, "slow-delivery").await;
        assert_eq!(committed + queued, 1);
    }

    #[tokio::test]
    async fn delivery_heartbeat_at_exact_expiry_drops_work_without_reviving_claim() {
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        let directory = tempfile::tempdir().unwrap();
        let delivery =
            seed_live_delivery(&db, directory.path(), "expired-heartbeat", "expired-root").await;
        let mut clock = ControlledClaimGuard::install(&manager, &delivery);
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                run_product_creation_until_closed(&manager, &delivery, async {
                    release_rx.await.unwrap();
                    panic!("expired delivery must be dropped rather than resumed");
                })
                .await
            }
        });
        clock.observe_renewal().await;
        let before = product_creation_job(&db, "expired-heartbeat").await;
        clock.heartbeat_after(chrono::Duration::seconds(30));
        let error = phoenix_time::timer::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(
            error,
            "product creation claim was lost during heartbeat renewal"
        );
        assert!(release_tx.send(()).is_err());
        assert_eq!(product_creation_job(&db, "expired-heartbeat").await, before);
        assert_eq!(
            global_objective_artifact_counts(&db, "expired-heartbeat").await,
            (0, 0)
        );
    }

    #[tokio::test]
    async fn delivery_heartbeat_observes_committed_cancellation_and_drops_work() {
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        let directory = tempfile::tempdir().unwrap();
        let delivery = seed_live_delivery(
            &db,
            directory.path(),
            "cancel-heartbeat",
            "cancel-heartbeat-root",
        )
        .await;
        let mut clock = ControlledClaimGuard::install(&manager, &delivery);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                run_product_creation_until_closed(
                    &manager,
                    &delivery,
                    Box::pin(async {
                        started_tx.send(()).unwrap();
                        release_rx.await.unwrap();
                        Box::pin(deliver_product_creation_objective_inner(
                            &manager, &delivery,
                        ))
                        .await
                    }),
                )
                .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(1), started_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .cancel_product_creation("cancel-heartbeat", clock.now)
            .await
            .unwrap());
        clock.heartbeat_after(chrono::Duration::seconds(10));
        let error = phoenix_time::timer::timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(
            error,
            "product creation claim was lost during heartbeat renewal"
        );
        assert!(release_tx.send(()).is_err());
        assert_eq!(
            global_objective_artifact_counts(&db, "cancel-heartbeat").await,
            (0, 0)
        );
        assert_eq!(
            db.get_product_creation_job("cancel-heartbeat")
                .await
                .unwrap()
                .unwrap()
                .status,
            "cancelling"
        );
    }

    #[tokio::test]
    async fn delivery_heartbeat_stops_replaced_claim_instead_of_awaiting_unfenced_work() {
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        let directory = tempfile::tempdir().unwrap();
        let delivery =
            seed_live_delivery(&db, directory.path(), "replace-delivery", "replace-root").await;
        let mut clock = ControlledClaimGuard::install(&manager, &delivery);
        let old_claim = delivery.claim.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                run_product_creation_until_closed(
                    &manager,
                    &delivery,
                    Box::pin(async {
                        started_tx.send(()).unwrap();
                        release_rx.await.unwrap();
                        Box::pin(deliver_product_creation_objective_inner(
                            &manager, &delivery,
                        ))
                        .await
                    }),
                )
                .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(1), started_rx)
            .await
            .unwrap()
            .unwrap();
        sqlx::query(
            "UPDATE product_creation_jobs
             SET claim_generation = claim_generation + 1,
                 claim_worker_id = 'replacement', claim_token = 'replacement-token',
                 claim_lease_until_unix_micros = ?1
             WHERE request_id = 'replace-delivery'",
        )
        .bind((clock.now + chrono::Duration::seconds(30)).timestamp_micros())
        .execute(db.pool())
        .await
        .unwrap();
        let replacement = product_creation_job(&db, "replace-delivery").await;
        assert!(replacement.claim_generation > old_claim.generation);
        clock.heartbeat_after(chrono::Duration::seconds(10));
        let error = phoenix_time::timer::timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(
            error,
            "product creation claim was lost during heartbeat renewal"
        );
        assert!(
            release_tx.send(()).is_err(),
            "lost-claim work must have been dropped"
        );
        assert_eq!(
            db.get_product_creation_job("replace-delivery")
                .await
                .unwrap()
                .unwrap(),
            replacement
        );
        assert_eq!(
            global_objective_artifact_counts(&db, "replace-delivery").await,
            (0, 0)
        );
        assert!(db.get_conversation("replace-root").await.unwrap().archived);
    }

    #[tokio::test]
    async fn fatal_authority_closure_drops_pending_delivery_without_late_enqueue() {
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone());
        let directory = tempfile::tempdir().unwrap();
        let delivery =
            seed_live_delivery(&db, directory.path(), "fatal-delivery", "fatal-root").await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                run_product_creation_until_closed(
                    &manager,
                    &delivery,
                    Box::pin(async {
                        started_tx.send(()).unwrap();
                        release_rx.await.unwrap();
                        Box::pin(deliver_product_creation_objective_inner(
                            &manager, &delivery,
                        ))
                        .await
                    }),
                )
                .await
            }
        });
        started_rx.await.unwrap();
        let before = db
            .get_product_creation_job("fatal-delivery")
            .await
            .unwrap()
            .unwrap();
        manager.signal_fatal_local_authority("test_product_delivery_closure");
        let error = phoenix_time::timer::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(
            error,
            "product creation stopped after fatal local authority closure"
        );
        assert!(release_tx.send(()).is_err());
        assert_eq!(
            db.get_product_creation_job("fatal-delivery")
                .await
                .unwrap()
                .unwrap(),
            before
        );
        assert_eq!(
            global_objective_artifact_counts(&db, "fatal-delivery").await,
            (0, 0)
        );
        assert!(db.get_conversation("fatal-root").await.unwrap().archived);
    }

    async fn claim_delivery_attempt(
        db: &Database,
        request_id: &str,
        attempt_label: &str,
        claim_time: chrono::DateTime<chrono::Utc>,
    ) -> crate::db::ClaimedProductCreationJob {
        db.claim_next_product_creation_delivery(
            &format!("delivery-worker-{attempt_label}"),
            &format!("delivery-token-{attempt_label}"),
            claim_time,
            chrono::Duration::minutes(5),
        )
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("expected delivery claim for {request_id} at {claim_time}"))
    }

    async fn global_objective_artifact_counts(db: &Database, request_id: &str) -> (i64, i64) {
        let committed_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE message_id = ?1")
                .bind(request_id)
                .fetch_one(db.pool())
                .await
                .unwrap();
        let queued_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM steering_messages WHERE message_id = ?1")
                .bind(request_id)
                .fetch_one(db.pool())
                .await
                .unwrap();
        (committed_count, queued_count)
    }
    struct RetryIdentityExpectations {
        job_count: i64,
        product_count: i64,
        artifact_delta: (i64, i64),
        total_delta: i64,
    }

    async fn assert_retry_identity_job_state(
        db: &Database,
        request_id: &str,
        conversation_id: &str,
        accepted_product_id: &phoenix_core::domain::close::ProductConversationId,
        expected_status: &str,
    ) -> crate::db::ProductCreationJobRecord {
        let job = db
            .get_product_creation_job(request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.product_conversation_id, *accepted_product_id);
        assert_eq!(job.published_product_id, Some(accepted_product_id.clone()));
        assert_eq!(
            job.published_conversation_id.as_deref(),
            Some(conversation_id)
        );
        assert_eq!(job.last_error.as_deref(), Some("steering queue is full"));
        assert_eq!(job.status, expected_status);
        assert!(db
            .get_steering_acceptance_fingerprint(conversation_id, request_id)
            .await
            .unwrap()
            .is_none());
        job
    }

    async fn assert_retry_identity_counts(
        db: &Database,
        request_id: &str,
        expected_published_product_id: &phoenix_core::domain::close::ProductConversationId,
        expected_published_conversation_id: &str,
        expectations: RetryIdentityExpectations,
    ) {
        let job_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM product_creation_jobs")
            .fetch_one(db.pool())
            .await
            .unwrap();
        let product_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM product_conversations")
            .fetch_one(db.pool())
            .await
            .unwrap();
        let published_root_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM product_creation_jobs
             WHERE published_product_id IS NOT NULL
                OR published_conversation_id IS NOT NULL",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        let transcript_count_for_request_publication: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM conversations
             WHERE product_conversation_id = (
                 SELECT published_product_id
                 FROM product_creation_jobs
                 WHERE request_id = ?1
             )",
        )
        .bind(request_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        let (committed_objective_count, queued_objective_count) =
            global_objective_artifact_counts(db, request_id).await;
        let published = db
            .get_product_creation_job(request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job_count, expectations.job_count);
        assert_eq!(product_count, expectations.product_count);
        assert_eq!(published_root_count, 1);
        assert_eq!(transcript_count_for_request_publication, 1);
        assert_eq!(
            published.published_product_id,
            Some(expected_published_product_id.clone())
        );
        assert_eq!(
            published.published_conversation_id.as_deref(),
            Some(expected_published_conversation_id)
        );
        assert_eq!(
            committed_objective_count + queued_objective_count,
            expectations.total_delta
        );
        if expectations.artifact_delta != (-1, -1) {
            assert_eq!(
                (committed_objective_count, queued_objective_count),
                expectations.artifact_delta
            );
        }
    }

    async fn exhaust_delivery_into_failed_state(
        db: &Database,
        manager: &Arc<RuntimeManager>,
        request_id: &str,
        conversation_id: &str,
        accepted_product_id: &phoenix_core::domain::close::ProductConversationId,
        first_claim_time: chrono::DateTime<chrono::Utc>,
    ) -> chrono::DateTime<chrono::Utc> {
        let mut claim_time = first_claim_time;
        let mut last_delivery_lease_until = first_claim_time;
        for attempt in 1..=4 {
            let delivery =
                claim_delivery_attempt(db, request_id, &attempt.to_string(), claim_time).await;
            assert_eq!(
                delivery.job.published_product_id,
                Some(accepted_product_id.clone())
            );
            assert_eq!(
                delivery.job.published_conversation_id.as_deref(),
                Some(conversation_id)
            );

            let error = Box::pin(deliver_product_creation_objective(manager, &delivery))
                .await
                .unwrap_err();
            assert_eq!(error, "steering queue is full");
            last_delivery_lease_until = delivery.claim.lease_until;

            let expected_status = if attempt < 4 {
                "delivery_pending"
            } else {
                "delivery_failed"
            };
            let job = assert_retry_identity_job_state(
                db,
                request_id,
                conversation_id,
                accepted_product_id,
                expected_status,
            )
            .await;

            if attempt < 4 {
                claim_time = job
                    .delivery_retry_at
                    .expect("retryable delivery failure schedules a next attempt")
                    + chrono::Duration::seconds(1);
            } else {
                assert!(job.delivery_retry_at.is_none());
            }
        }
        last_delivery_lease_until
    }

    async fn create_non_target_conversation_and_enqueue(
        db: &Database,
        manager: &Arc<RuntimeManager>,
        cwd: &str,
    ) {
        let other_conversation_id = "conv-retry-other";
        db.create_conversation(
            other_conversation_id,
            other_conversation_id,
            cwd,
            true,
            None,
            None,
        )
        .await
        .unwrap();
        manager
            .enqueue_steer_message(
                other_conversation_id,
                Event::SteerMessage {
                    origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
                    text: "non-target".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "non-target-message".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "product-create:non-target",
            )
            .await
            .unwrap();
    }

    async fn assert_explicit_retry_publish_success(
        db: &Database,
        manager: &Arc<RuntimeManager>,
        request_id: &str,
        conversation_id: &str,
        accepted_product_id: &phoenix_core::domain::close::ProductConversationId,
        claim_time: chrono::DateTime<chrono::Utc>,
    ) {
        let retried = claim_delivery_attempt(db, request_id, "explicit-retry", claim_time).await;
        assert_eq!(retried.job.product_conversation_id, *accepted_product_id);
        assert_eq!(
            retried.job.published_product_id,
            Some(accepted_product_id.clone())
        );
        assert_eq!(
            retried.job.published_conversation_id.as_deref(),
            Some(conversation_id)
        );

        Box::pin(deliver_product_creation_objective(manager, &retried))
            .await
            .unwrap();
        let origin: String = sqlx::query_scalar("SELECT origin_kind FROM steering_messages WHERE message_id = ?1 UNION ALL SELECT origin_kind FROM messages WHERE message_id = ?1 LIMIT 1").bind(request_id).fetch_one(db.pool()).await.unwrap();
        assert_eq!(origin, "user_api");

        let completed = db
            .get_product_creation_job(request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(completed.status, "published");
        assert_eq!(completed.product_conversation_id, *accepted_product_id);
        assert_eq!(
            completed.published_product_id,
            Some(accepted_product_id.clone())
        );
        assert_eq!(
            completed.published_conversation_id.as_deref(),
            Some(conversation_id)
        );
        assert_eq!(
            db.get_steering_acceptance_fingerprint(conversation_id, request_id)
                .await
                .unwrap(),
            Some(phoenix_db::SteeringAcceptanceFingerprint::Exact(
                "product-create:req-retry-identities".to_string()
            ))
        );
    }

    #[tokio::test]
    async fn internal_creation_objective_is_literal_agent_content() {
        let root = tempfile::tempdir().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        db.create_conversation(
            "literal-objective",
            "literal-objective",
            root.path().to_str().unwrap(),
            false,
            None,
            None,
        )
        .await
        .unwrap();
        let source_instance_id = db.instance_id().await.unwrap();
        let manager = test_runtime_manager(db);
        let origin = crate::db::ProductCreationOrigin::InternalConversation {
            source_instance_id,
            product_conversation_id: "coordinator-product".parse().unwrap(),
            transcript_id: "coordinator-source".into(),
            source_call: phoenix_core::domain::db_schema::SourceToolCall {
                message_id: "assistant-source".into(),
                tool_use_id: "create-call".into(),
            },
        };
        // Neither an @token nor an unknown /skill may be expanded for agent input.
        for objective in ["Read @missing.md", "/missing-skill @missing.md"] {
            let expanded = expand_product_creation_objective(
                &manager,
                "literal-objective",
                objective,
                &origin,
            )
            .await
            .unwrap();
            assert_eq!(expanded.display_text, objective);
            assert!(expanded.llm_text.is_none());
            assert!(expanded.skill_invocation.is_none());
        }
    }

    #[tokio::test]
    async fn historical_internal_creation_objective_remains_literal() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("notes.md"), "should not be expanded").unwrap();
        let db = Database::open_in_memory().await.unwrap();
        db.create_conversation(
            "historical-objective",
            "historical-objective",
            root.path().to_str().unwrap(),
            false,
            None,
            None,
        )
        .await
        .unwrap();
        db.accept_product_creation(
            "historical-origin-job",
            &ProductCreationIntent {
                access_plan: None,
                origin: crate::db::ProductCreationOrigin::UserApi,
                cwd: root.path().to_string_lossy().into_owned(),
                objective: "Read @notes.md".into(),
                model: None,
                effort: None,
                images: Vec::new(),
                llm_language: LlmLanguage::Caveman,
                workspace: crate::db::ProductCreationWorkspace::default(),
            },
        )
        .await
        .unwrap();
        sqlx::query("UPDATE product_creation_jobs SET objective_origin = 'historical_internal', objective_source_product_conversation_id = 'pc_source', objective_source_transcript_id = char(9), objective_source_message_id = 'message', objective_source_tool_use_id = 'tool' WHERE request_id = 'historical-origin-job'")
            .execute(db.pool())
            .await
            .unwrap();
        let origin = db
            .get_product_creation_job("historical-origin-job")
            .await
            .unwrap()
            .unwrap()
            .intent
            .origin;
        assert!(matches!(
            &origin,
            crate::db::ProductCreationOrigin::HistoricalInternal(_)
        ));
        let manager = test_runtime_manager(db);

        let expanded = expand_product_creation_objective(
            &manager,
            "historical-objective",
            "Read @notes.md",
            &origin,
        )
        .await
        .unwrap();
        assert_eq!(expanded.display_text, "Read @notes.md");
        assert!(expanded.llm_text.is_none());
        assert!(expanded.skill_invocation.is_none());
    }

    #[tokio::test]
    async fn initial_objective_expands_against_published_conversation_root() {
        let root = tempfile::tempdir().unwrap();
        let skill_dir = root.path().join(".claude/skills/probe-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: probe-skill\ndescription: Probe\n---\npublished root contents $ARGUMENTS",
        )
        .unwrap();
        let db = Database::open_in_memory().await.unwrap();
        db.create_conversation(
            "expanded-product-objective",
            "expanded-product-objective",
            root.path().to_string_lossy().as_ref(),
            true,
            None,
            None,
        )
        .await
        .unwrap();
        let manager = RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::new_empty()),
            PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        );

        for origin in [
            crate::db::ProductCreationOrigin::UnknownHistorical,
            crate::db::ProductCreationOrigin::UserApi,
            crate::db::ProductCreationOrigin::SlackGateway {
                request_id: "slack-request".into(),
            },
        ] {
            let expanded = expand_product_creation_objective(
                &manager,
                "expanded-product-objective",
                "/probe-skill read @notes.md",
                &origin,
            )
            .await
            .unwrap();
            assert_eq!(expanded.display_text, "/probe-skill read @notes.md");
            assert!(expanded
                .llm_text
                .as_deref()
                .is_some_and(|text| text.contains("published root contents read @notes.md")));
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn exact_fingerprint_replay_with_stale_delivery_claim_remains_pending() {
        let db = Database::open_in_memory().await.unwrap();
        let intent = ProductCreationIntent {
            access_plan: None,
            origin: phoenix_db::ProductCreationOrigin::UserApi,
            cwd: "/repo/a".to_string(),
            objective: "deliver objective".to_string(),
            model: None,
            effort: None,
            images: Vec::new(),
            llm_language: LlmLanguage::Caveman,
            workspace: crate::db::ProductCreationWorkspace::default(),
        };
        db.accept_product_creation("req-stale-delivery", &intent)
            .await
            .unwrap();
        let provisioning = db
            .claim_product_creation(
                "req-stale-delivery",
                "provisioner",
                "provision-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let conversation_id = "conv-stale-delivery";
        let conversation = stale_delivery_conversation(
            conversation_id,
            &provisioning.job.product_conversation_id,
            &intent.cwd,
        );
        advance_product_metadata_for_test(&db, &provisioning).await;
        assert!(db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "req-stale-delivery".to_string(),
                claim: provisioning.claim.clone(),
                conversation,
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::AllocatedWorktree {
                    cwd: intent.cwd.clone(),
                    worktree_path: intent.cwd.clone(),
                    branch_name: None,
                    base_branch: None
                },
                git_publication: Some(ProductCreationGitPublicationFacts {
                    exact_checkout_oid: "repo-id".to_string(),
                    repository_root: intent.cwd.clone(),
                }),
            })
            .await
            .unwrap());
        let delivery = crate::db::ClaimedProductCreationJob {
            claim: provisioning.claim,
            job: db
                .get_product_creation_job("req-stale-delivery")
                .await
                .unwrap()
                .unwrap(),
        };
        db.append_product_creation_steering_entry(
            &delivery,
            &phoenix_core::domain::sm_event::SteerEntry {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                text: intent.objective.clone(),
                llm_text: None,
                images: Vec::new(),
                files: Vec::new(),
                message_id: "req-stale-delivery".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
            "product-create:req-stale-delivery",
        )
        .await
        .unwrap();
        let pending = db
            .get_product_creation_job("req-stale-delivery")
            .await
            .unwrap()
            .unwrap();
        let stale_delivery = crate::db::ClaimedProductCreationJob {
            claim: crate::db::ProductCreationClaim {
                worker_id: pending.claim_worker_id.clone().unwrap(),
                token: "stale-token".to_string(),
                generation: pending.claim_generation,
                lease_until: pending.claim_lease_until.unwrap(),
            },
            job: pending,
        };
        let manager = test_runtime_manager(db.clone());

        let error = Box::pin(deliver_product_creation_objective(
            &manager,
            &stale_delivery,
        ))
        .await
        .unwrap_err();
        assert_eq!(error, "product creation claim was lost before processing");
        let still_pending = db
            .get_product_creation_job("req-stale-delivery")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(still_pending.status, "delivery_pending");
        assert!(db.get_conversation(conversation_id).await.unwrap().archived);
    }

    #[tokio::test]
    async fn explicit_retry_after_queue_full_reuses_published_identities_without_duplicate_aggregate(
    ) {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().to_string_lossy().to_string();
        let db = Database::open_in_memory().await.unwrap();
        let request_id = "req-retry-identities";
        let conversation_id = "conv-retry-identities";
        let manager = test_runtime_manager(db.clone());
        let (_intent, accepted_product_id, publish_claim_lease_until) =
            seed_retry_identity_delivery(
                &db,
                &cwd,
                request_id,
                conversation_id,
                "deliver objective",
            )
            .await;
        let baseline_artifact_counts = global_objective_artifact_counts(&db, request_id).await;
        assert_eq!(baseline_artifact_counts, (0, 0));
        let baseline_job_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM product_creation_jobs")
                .fetch_one(db.pool())
                .await
                .unwrap();
        let baseline_product_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM product_conversations")
                .fetch_one(db.pool())
                .await
                .unwrap();
        let capacity_full = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let prior_capacity =
            db.test_block_steering_conversation(conversation_id, Arc::clone(&capacity_full));
        assert!(prior_capacity.is_none());

        create_non_target_conversation_and_enqueue(&db, &manager, &cwd).await;

        let last_delivery_lease_until = Box::pin(exhaust_delivery_into_failed_state(
            &db,
            &manager,
            request_id,
            conversation_id,
            &accepted_product_id,
            publish_claim_lease_until + chrono::Duration::seconds(1),
        ))
        .await;

        assert_retry_identity_counts(
            &db,
            request_id,
            &accepted_product_id,
            conversation_id,
            RetryIdentityExpectations {
                job_count: baseline_job_count,
                product_count: baseline_product_count + 1,
                artifact_delta: baseline_artifact_counts,
                total_delta: 0,
            },
        )
        .await;
        assert!(db
            .get_steering_acceptance_fingerprint(conversation_id, request_id)
            .await
            .unwrap()
            .is_none());
        capacity_full.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(db
            .test_unblock_steering_conversation(conversation_id)
            .is_some());
        assert!(db
            .retry_failed_product_creation_delivery(request_id)
            .await
            .unwrap());
        Box::pin(assert_explicit_retry_publish_success(
            &db,
            &manager,
            request_id,
            conversation_id,
            &accepted_product_id,
            last_delivery_lease_until + chrono::Duration::seconds(1),
        ))
        .await;
        assert_retry_identity_counts(
            &db,
            request_id,
            &accepted_product_id,
            conversation_id,
            RetryIdentityExpectations {
                job_count: baseline_job_count,
                product_count: baseline_product_count + 1,
                artifact_delta: (-1, -1),
                total_delta: 1,
            },
        )
        .await;
    }
}

#[cfg(test)]
mod product_creation_path_classification_tests {
    use super::*;

    #[test]
    fn newly_created_standalone_directory_has_no_repository() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("standalone");
        std::fs::create_dir(&cwd).unwrap();

        assert_eq!(discover_product_repository(&cwd).unwrap(), None);
    }

    #[test]
    fn localized_environment_still_classifies_standalone_directory_as_direct() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("standalone");
        std::fs::create_dir(&cwd).unwrap();

        let localized_probe = crate::git_ops::run_git_with_env(
            &cwd,
            &["rev-parse", "--show-toplevel"],
            &[("LC_ALL", "de_DE.UTF-8")],
        );
        assert!(localized_probe.is_err());
        assert_eq!(discover_product_repository(&cwd).unwrap(), None);
    }

    #[test]
    fn newly_created_subdirectory_in_repository_is_git_backed() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_ops::run_git(repo.path(), &["init"]).unwrap();
        let cwd = repo.path().join("new-product");
        std::fs::create_dir(&cwd).unwrap();

        let discovered = discover_product_repository(&cwd).unwrap().unwrap();
        assert_eq!(Path::new(&discovered), repo.path().canonicalize().unwrap());
    }
}

#[cfg(test)]
mod product_creation_ignore_tests {
    use super::*;

    #[test]
    fn staging_ignore_uses_common_exclude_without_rewriting_gitignore() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_ops::run_git(repo.path(), &["init"]).unwrap();
        let gitignore = repo.path().join(".gitignore");
        let original = b"target/\n\xff\xfe\n";
        std::fs::write(&gitignore, original).unwrap();

        ensure_phoenix_staging_ignored(repo.path()).unwrap();
        ensure_phoenix_staging_ignored(repo.path()).unwrap();

        assert_eq!(std::fs::read(gitignore).unwrap(), original);
        let common_dir =
            crate::git_ops::run_git(repo.path(), &["rev-parse", "--git-common-dir"]).unwrap();
        let exclude = repo.path().join(common_dir.trim()).join("info/exclude");
        let contents = std::fs::read_to_string(exclude).unwrap();
        assert_eq!(
            contents
                .lines()
                .filter(|line| *line == "/.phoenix/")
                .count(),
            1
        );
    }

    #[test]
    fn staging_ignore_separates_from_unterminated_common_exclude() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_ops::run_git(repo.path(), &["init"]).unwrap();
        let common_dir =
            crate::git_ops::run_git(repo.path(), &["rev-parse", "--git-common-dir"]).unwrap();
        let exclude = repo.path().join(common_dir.trim()).join("info/exclude");
        std::fs::write(&exclude, "existing-rule").unwrap();

        ensure_phoenix_staging_ignored(repo.path()).unwrap();

        assert_eq!(
            std::fs::read_to_string(exclude).unwrap(),
            "existing-rule\n/.phoenix/\n"
        );
    }
}

#[cfg(test)]
mod product_creation_staging_ownership_tests {
    use super::*;

    fn initialized_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        crate::git_ops::run_git(repo.path(), &["init"]).unwrap();
        crate::git_ops::run_git(repo.path(), &["config", "user.email", "test@example.com"])
            .unwrap();
        crate::git_ops::run_git(repo.path(), &["config", "user.name", "Test User"]).unwrap();
        std::fs::write(repo.path().join("README"), "test").unwrap();
        crate::git_ops::run_git(repo.path(), &["add", "README"]).unwrap();
        crate::git_ops::run_git(repo.path(), &["commit", "-m", "initial"]).unwrap();
        repo
    }

    fn add_detached_worktree(repo: &Path, path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            repo,
            &[
                "worktree",
                "add",
                "--detach",
                path.to_string_lossy().as_ref(),
                "HEAD",
            ],
        )
        .unwrap();
    }

    #[test]
    fn occupied_ordinary_directory_is_preserved_before_ownership_proof() {
        let repo = initialized_repo();
        let path = repo.path().join(".phoenix/worktrees/replaced");
        std::fs::create_dir_all(&path).unwrap();
        let user_file = path.join("user-owned");
        std::fs::write(&user_file, "preserve me").unwrap();
        let oid = crate::git_ops::run_git(repo.path(), &["rev-parse", "HEAD"]).unwrap();

        assert!(
            verify_existing_product_creation_staging(&path, oid.trim(), Some("owner-token"))
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(user_file).unwrap(), "preserve me");
    }

    #[tokio::test]
    async fn matching_owner_marker_authorizes_staging_removal() {
        let repo = initialized_repo();
        let path = repo.path().join(".phoenix/worktrees/owned");
        add_detached_worktree(repo.path(), &path);
        write_product_creation_owner_marker(&path, "owner-token").unwrap();

        let outcome = cleanup_unpublished_product_staging_path(
            Some(path.to_string_lossy().as_ref()),
            Some(repo.path().to_string_lossy().as_ref()),
            Some("owner-token"),
        )
        .await
        .unwrap()
        .unwrap();

        assert_eq!(outcome, StagingCleanupOutcome::Cleaned);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn absent_staging_resource_is_already_reconciled() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("absent");

        let outcome = cleanup_unpublished_product_staging_path(
            Some(path.to_string_lossy().as_ref()),
            Some(root.path().to_string_lossy().as_ref()),
            Some("owner-token"),
        )
        .await
        .unwrap()
        .unwrap();

        assert_eq!(outcome, StagingCleanupOutcome::AlreadyAbsent);
    }

    #[tokio::test]
    async fn same_path_and_oid_replacement_is_preserved_as_ownership_conflict() {
        let repo = initialized_repo();
        let path = repo.path().join(".phoenix/worktrees/replaced");
        add_detached_worktree(repo.path(), &path);
        write_product_creation_owner_marker(&path, "original-owner").unwrap();
        crate::git_ops::run_git(
            repo.path(),
            &[
                "worktree",
                "remove",
                "--force",
                path.to_string_lossy().as_ref(),
            ],
        )
        .unwrap();
        add_detached_worktree(repo.path(), &path);
        let replacement_file = path.join("replacement-owned-by-user");
        std::fs::write(&replacement_file, "preserve me").unwrap();

        let outcome = cleanup_unpublished_product_staging_path(
            Some(path.to_string_lossy().as_ref()),
            Some(repo.path().to_string_lossy().as_ref()),
            Some("original-owner"),
        )
        .await
        .unwrap()
        .unwrap();

        assert_eq!(
            outcome,
            StagingCleanupOutcome::OwnershipConflict(StagingOwnershipConflict::OwnerMarkerMissing)
        );
        assert_eq!(
            std::fs::read_to_string(replacement_file).unwrap(),
            "preserve me"
        );
    }
}

#[cfg(test)]
mod partial_worktree_cleanup_tests {
    use super::*;

    #[test]
    fn cleanup_removes_unregistered_partial_directory() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_ops::run_git(repo.path(), &["init"]).unwrap();
        let partial = repo.path().join(".phoenix/worktrees/conversation");
        std::fs::create_dir_all(&partial).unwrap();
        std::fs::write(partial.join("partial"), b"incomplete").unwrap();

        remove_owned_worktree_for_cleanup(&repo.path().to_string_lossy(), &partial).unwrap();
        assert!(!partial.exists());
    }
}

#[cfg(test)]
mod worktree_repository_ownership_tests {
    use super::*;

    #[test]
    fn standalone_checkout_is_not_adopted_for_reserved_repository() {
        let expected = tempfile::tempdir().unwrap();
        let foreign = tempfile::tempdir().unwrap();
        crate::git_ops::run_git(expected.path(), &["init"]).unwrap();
        crate::git_ops::run_git(foreign.path(), &["init"]).unwrap();

        let error = validate_worktree_belongs_to_repository(
            &expected.path().to_string_lossy(),
            foreign.path(),
        )
        .expect_err("foreign checkout must not be adopted");
        assert_eq!(error.1, ErrorKind::InvalidRequest);
    }
}

#[cfg(test)]
mod missing_resource_cleanup_tests {
    use super::*;

    #[test]
    fn missing_repository_and_resource_are_already_reconciled() {
        let root = tempfile::tempdir().unwrap();
        assert!(missing_repository_and_resource(
            &root.path().join("repo"),
            &root.path().join("worktree")
        ));
    }

    #[test]
    fn absent_resource_with_live_repository_requires_locking() {
        let repo = tempfile::tempdir().unwrap();
        assert!(!missing_repository_and_resource(
            repo.path(),
            &repo.path().join("worktree")
        ));
    }
}

#[cfg(test)]
mod bootstrap_stage_recovery_tests {
    use super::*;
    use phoenix_core::domain::creation_protocol::CreationStage;

    #[test]
    fn metadata_is_not_recommitted_when_bootstrap_replays() {
        assert!(!creation_metadata_needs_commit(
            CreationStage::CommitMetadata
        ));
        assert!(!creation_metadata_needs_commit(
            CreationStage::BootstrapInitialTurn
        ));
    }

    #[test]
    fn metadata_is_committed_after_initial_message_expansion() {
        assert!(creation_metadata_needs_commit(
            CreationStage::ExpandInitialMessage
        ));
    }
}

#[cfg(test)]
mod runtime_bootstrap_settlement_tests {
    use super::*;

    #[tokio::test]
    async fn runtime_delivery_waits_for_finalize_checkpoint() {
        let (checkpoint_started_tx, checkpoint_started_rx) = tokio::sync::oneshot::channel();
        let (release_checkpoint_tx, release_checkpoint_rx) = tokio::sync::oneshot::channel();
        let (delivery_started_tx, mut delivery_started_rx) = tokio::sync::oneshot::channel();

        let settlement = checkpoint_then_deliver_creation(
            || async move {
                checkpoint_started_tx.send(()).unwrap();
                release_checkpoint_rx.await.unwrap();
                Ok(())
            },
            || async move {
                delivery_started_tx.send(()).unwrap();
                Ok(())
            },
        );
        tokio::pin!(settlement);

        tokio::select! {
            result = checkpoint_started_rx => result.unwrap(),
            result = &mut settlement => panic!("settlement completed before checkpoint gate: {result:?}"),
        }
        assert!(matches!(
            delivery_started_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        release_checkpoint_tx.send(()).unwrap();
        settlement.await.unwrap();
        delivery_started_rx.await.unwrap();
    }

    #[tokio::test]
    async fn fatal_closure_between_finalize_and_delivery_defers_creation_job() {
        let fatal_closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let close_after_checkpoint = Arc::clone(&fatal_closed);
        let observe_closed_delivery = Arc::clone(&fatal_closed);

        let delivery = checkpoint_then_deliver_creation(
            || async move {
                close_after_checkpoint.store(true, std::sync::atomic::Ordering::Release);
                Ok(())
            },
            || async move {
                assert!(observe_closed_delivery.load(std::sync::atomic::Ordering::Acquire));
                Err("runtime admission closed after fatal local authority loss".to_string())
            },
        )
        .await;

        assert!(matches!(
            classify_creation_delivery(
                delivery,
                fatal_closed.load(std::sync::atomic::Ordering::Acquire)
            ),
            Err(CreationProvisionError::FatalAuthorityDeferred)
        ));
    }

    #[tokio::test]
    async fn blocking_worktree_operation_retains_owner_after_awaiter_is_cancelled() {
        let fence = crate::runtime::FatalLocalAuthorityFence::new();
        let admitted = fence
            .try_acquire()
            .expect("admit blocking worktree operation");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let awaiting = tokio::spawn(run_admitted_blocking(admitted, move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        }));
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();

        awaiting.abort();
        let _ = awaiting.await;
        fence.close("test_blocking_worktree_operation");
        assert_eq!(fence.owners_at_first_close(), Some(1));
        assert_eq!(fence.owner_count(), 1);

        release_tx.send(()).unwrap();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), fence.wait_for_owners())
            .await
            .expect("blocking worktree owner drains after operation completes");
        assert_eq!(fence.owner_count(), 0);
    }

    #[tokio::test]
    async fn blocking_composition_cleanup_retains_process_authority_after_awaiter_is_cancelled() {
        let fence = crate::runtime::FatalLocalAuthorityFence::new();
        let admitted = fence
            .try_acquire()
            .expect("admit blocking composition cleanup");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let awaiting = tokio::spawn(run_admitted_blocking(admitted, move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        }));
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();

        awaiting.abort();
        let _ = awaiting.await;
        fence.close("test_composition_cleanup");
        assert_eq!(fence.owners_at_first_close(), Some(1));
        assert_eq!(fence.owner_count(), 1);

        release_tx.send(()).unwrap();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), fence.wait_for_owners())
            .await
            .expect("composition cleanup owner drains after blocking work completes");
        assert_eq!(fence.owner_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn closure_during_blocked_creation_stops_heartbeat_and_stage_work() {
        let (process_started_tx, process_started_rx) = tokio::sync::oneshot::channel();
        let (_release_process_tx, release_process_rx) = tokio::sync::oneshot::channel::<()>();
        let renewals = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_renewals = Arc::clone(&renewals);
        let (close_tx, close_rx) = tokio::sync::oneshot::channel();

        let worker = tokio::spawn(process_claimed_job_until_closed(
            || async move {
                process_started_tx.send(()).unwrap();
                let _ = release_process_rx.await;
                panic!("blocked creation stage resumed after fatal closure");
            },
            move || {
                observed_renewals.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                async { Ok(crate::db::CreationCasOutcome::Applied) }
            },
            || async move {
                close_rx.await.unwrap();
            },
        ));
        process_started_rx.await.unwrap();

        phoenix_time::timer::advance(std::time::Duration::from_secs(10)).await;
        tokio::task::yield_now().await;
        assert_eq!(renewals.load(std::sync::atomic::Ordering::Acquire), 1);

        close_tx.send(()).unwrap();
        assert!(matches!(
            worker.await.unwrap().unwrap(),
            CreationDrainControl::StopDrain
        ));
        phoenix_time::timer::advance(std::time::Duration::from_secs(30)).await;
        assert_eq!(renewals.load(std::sync::atomic::Ordering::Acquire), 1);
    }

    /// The job owns the only connection the renewal could use, and lets go of it as
    /// soon as it is polled. A renewal that waits must not stop that from happening.
    #[tokio::test]
    async fn a_waiting_renewal_keeps_its_job_polled_so_the_job_can_release_the_pool() {
        let directory = tempfile::tempdir().unwrap();
        let db = crate::db::Database::open_migrated_for_test(
            directory.path().join("renewal.db").to_str().unwrap(),
        )
        .await
        .unwrap();
        let mut held = Vec::new();
        for _ in 1..db.pool().options().get_max_connections() {
            held.push(db.pool().acquire().await.unwrap());
        }
        let (renewing_tx, renewing_rx) = tokio::sync::oneshot::channel();
        let (renewed_tx, renewed_rx) = tokio::sync::oneshot::channel();
        let (job_pool, renewal_pool) = (db.pool().clone(), db.pool().clone());
        let mut signals = Some((renewing_tx, renewed_tx));
        phoenix_time::timer::pause();
        let worker = process_claimed_job_until_closed(
            || async move {
                let connection = job_pool.acquire().await.unwrap();
                renewing_rx.await.unwrap();
                drop(connection);
                renewed_rx.await.unwrap();
                Ok(CreationDrainControl::Continue)
            },
            move || {
                let signals = signals.take();
                let pool = renewal_pool.clone();
                async move {
                    if let Some((renewing, renewed)) = signals {
                        phoenix_time::timer::resume();
                        renewing.send(()).unwrap();
                        drop(pool.acquire().await.map_err(|error| error.to_string())?);
                        renewed.send(()).unwrap();
                    }
                    Ok(crate::db::CreationCasOutcome::Applied)
                }
            },
            std::future::pending::<()>,
        );
        let control =
            phoenix_time::timer::timeout(std::time::Duration::from_secs(25), Box::pin(worker))
                .await
                .expect("a renewal waiting for a connection stopped the job that held it")
                .unwrap();
        assert!(matches!(control, CreationDrainControl::Continue));
        drop(held);
    }

    #[derive(Clone, Copy)]
    enum DuringRenewal {
        Nothing,
        JobFinishes,
        OwnerCloses,
    }

    /// Starts a renewal, lets one thing happen while it waits, then lets it end.
    /// Returns the outcome, whether the renewal completed, and whether the job was
    /// already dropped while the renewal still waited.
    async fn renewal_in_flight(
        during: DuringRenewal,
        outcome: Result<(), &'static str>,
    ) -> (Driven<&'static str, &'static str>, bool, bool) {
        let completed = std::cell::Cell::new(false);
        let (to_job, to_owner, release) = (
            tokio::sync::Notify::new(),
            tokio::sync::Notify::new(),
            tokio::sync::Notify::new(),
        );
        let owners = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let job_owner = CountingOwner::acquire(&owners);
        let driven = drive_while_renewing(
            async {
                let _owner = job_owner;
                phoenix_time::timer::timeout(std::time::Duration::from_secs(30), to_job.notified())
                    .await
                    .expect("the job's signal is bounded by the driver's caller");
                "done"
            },
            to_owner.notified(),
            || std::future::ready(()),
            |()| async {
                match during {
                    DuringRenewal::Nothing => {}
                    DuringRenewal::JobFinishes => to_job.notify_one(),
                    DuringRenewal::OwnerCloses => to_owner.notify_one(),
                }
                phoenix_time::timer::timeout(
                    std::time::Duration::from_secs(30),
                    release.notified(),
                )
                .await
                .expect("the caller releases the renewal");
                completed.set(true);
                outcome
            },
        );
        let mut driven = std::pin::pin!(driven);
        let early = std::future::poll_fn(|cx| {
            use std::future::Future as _;
            let ready = (0..8).any(|_| driven.as_mut().poll(cx).is_ready());
            std::task::Poll::Ready(ready)
        })
        .await;
        assert!(!early, "returned while its renewal was still in flight");
        let job_gone = owners.load(std::sync::atomic::Ordering::Acquire) == 0;
        release.notify_one();
        let driven = phoenix_time::timer::timeout(std::time::Duration::from_secs(10), driven)
            .await
            .expect("the renewal's end releases the driver");
        (driven, completed.get(), job_gone)
    }

    #[tokio::test]
    async fn a_job_that_finishes_during_a_renewal_waits_for_it_and_keeps_its_result() {
        for outcome in [Ok(()), Err("claim lost")] {
            let (driven, completed, job_gone) =
                renewal_in_flight(DuringRenewal::JobFinishes, outcome).await;
            assert!(matches!(driven, Driven::Finished("done")));
            assert!(completed && job_gone);
        }
    }

    #[tokio::test]
    async fn closure_during_a_renewal_drops_the_job_at_once_and_sees_the_renewal_out() {
        for outcome in [Ok(()), Err("claim lost")] {
            let (driven, completed, job_gone) =
                renewal_in_flight(DuringRenewal::OwnerCloses, outcome).await;
            assert!(matches!(driven, Driven::Closed));
            assert!(completed && job_gone);
        }
    }

    #[tokio::test]
    async fn a_lost_claim_stops_an_unfinished_job() {
        let (driven, completed, job_gone) =
            renewal_in_flight(DuringRenewal::Nothing, Err("claim lost")).await;
        assert!(matches!(driven, Driven::NotRenewed("claim lost")));
        assert!(completed && !job_gone);
    }

    struct CountingOwner(Arc<std::sync::atomic::AtomicUsize>);

    impl CountingOwner {
        fn acquire(owners: &Arc<std::sync::atomic::AtomicUsize>) -> Self {
            owners.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Self(Arc::clone(owners))
        }
    }

    impl Drop for CountingOwner {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
    }

    #[tokio::test]
    async fn continue_retains_owner_through_processing_then_claims_next_pass() {
        let owners = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let admission_owners = Arc::clone(&owners);
        let claim_owners = Arc::clone(&owners);
        let claims = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_claims = Arc::clone(&claims);
        let (process_started_tx, process_started_rx) = tokio::sync::oneshot::channel();
        let (release_process_tx, release_process_rx) = tokio::sync::oneshot::channel();
        let mut process_started_tx = Some(process_started_tx);
        let mut release_process_rx = Some(release_process_rx);

        let drain = tokio::spawn(drain_claimed_jobs(
            move || Ok(CountingOwner::acquire(&admission_owners)),
            move || {
                assert_eq!(claim_owners.load(std::sync::atomic::Ordering::Acquire), 1);
                let claim_number =
                    observed_claims.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                async move {
                    if claim_number == 0 {
                        Ok(Some("job"))
                    } else {
                        Ok(None)
                    }
                }
            },
            move |_| {
                let process_started_tx = process_started_tx.take().unwrap();
                let release_process_rx = release_process_rx.take().unwrap();
                async move {
                    process_started_tx.send(()).unwrap();
                    release_process_rx.await.unwrap();
                    CreationDrainControl::Continue
                }
            },
        ));

        process_started_rx.await.unwrap();
        assert_eq!(owners.load(std::sync::atomic::Ordering::Acquire), 1);

        release_process_tx.send(()).unwrap();
        drain.await.unwrap().unwrap();

        assert_eq!(owners.load(std::sync::atomic::Ordering::Acquire), 0);
        assert_eq!(claims.load(std::sync::atomic::Ordering::Acquire), 2);
    }

    #[tokio::test]
    async fn stop_drain_retains_owner_through_processing_without_second_claim() {
        let owners = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let admission_owners = Arc::clone(&owners);
        let claim_owners = Arc::clone(&owners);
        let claims = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_claims = Arc::clone(&claims);
        let (process_started_tx, process_started_rx) = tokio::sync::oneshot::channel();
        let (release_process_tx, release_process_rx) = tokio::sync::oneshot::channel();
        let mut process_started_tx = Some(process_started_tx);
        let mut release_process_rx = Some(release_process_rx);

        let drain = tokio::spawn(drain_claimed_jobs(
            move || Ok(CountingOwner::acquire(&admission_owners)),
            move || {
                assert_eq!(claim_owners.load(std::sync::atomic::Ordering::Acquire), 1);
                observed_claims.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                async { Ok(Some("job")) }
            },
            move |_| {
                let process_started_tx = process_started_tx.take().unwrap();
                let release_process_rx = release_process_rx.take().unwrap();
                async move {
                    process_started_tx.send(()).unwrap();
                    release_process_rx.await.unwrap();
                    CreationDrainControl::StopDrain
                }
            },
        ));

        process_started_rx.await.unwrap();
        assert_eq!(owners.load(std::sync::atomic::Ordering::Acquire), 1);

        release_process_tx.send(()).unwrap();
        drain.await.unwrap().unwrap();

        assert_eq!(owners.load(std::sync::atomic::Ordering::Acquire), 0);
        assert_eq!(claims.load(std::sync::atomic::Ordering::Acquire), 1);
    }

    #[tokio::test]
    async fn fatal_deferral_stops_drain_before_second_job_claim() {
        let claims = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_claims = Arc::clone(&claims);
        let processed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed_processed = Arc::clone(&processed);

        drain_claimed_jobs(
            || Ok(()),
            move || {
                let claim_number =
                    observed_claims.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                async move {
                    match claim_number {
                        0 => Ok(Some("first-job")),
                        1 => Ok(Some("second-job")),
                        _ => Ok(None),
                    }
                }
            },
            move |job| {
                observed_processed.lock().unwrap().push(job);
                async move { CreationDrainControl::StopDrain }
            },
        )
        .await
        .unwrap();

        assert_eq!(claims.load(std::sync::atomic::Ordering::Acquire), 1);
        assert_eq!(*processed.lock().unwrap(), vec!["first-job"]);
    }

    #[tokio::test]
    async fn closure_between_jobs_prevents_second_claim() {
        let admitted = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let admission = Arc::clone(&admitted);
        let claims = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_claims = Arc::clone(&claims);
        let close_after_first = Arc::clone(&admitted);

        drain_claimed_jobs(
            move || {
                admission
                    .load(std::sync::atomic::Ordering::Acquire)
                    .then_some(())
                    .ok_or(())
            },
            move || {
                observed_claims.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                async { Ok(Some("job")) }
            },
            move |_| {
                close_after_first.store(false, std::sync::atomic::Ordering::Release);
                async { CreationDrainControl::Continue }
            },
        )
        .await
        .unwrap();

        assert_eq!(claims.load(std::sync::atomic::Ordering::Acquire), 1);
    }
}

#[cfg(test)]
mod existing_message_recovery_tests {
    use super::*;

    #[test]
    fn persisted_message_does_not_complete_job_while_state_is_provisioning() {
        let state = ConvState::Provisioning {
            job_id: "job".to_string(),
            phase: phoenix_core::domain::db_schema::ConversationCreationPhase::Provisioning,
        };
        assert!(!creation_state_allows_existing_message_completion(&state));
    }

    #[test]
    fn persisted_message_does_not_complete_job_before_llm_dispatch() {
        let state = ConvState::LlmRequesting { attempt: 1 };
        assert!(!creation_state_allows_existing_message_completion(&state));
    }

    #[test]
    fn persisted_message_completes_job_after_state_advances() {
        assert!(creation_state_allows_existing_message_completion(
            &ConvState::Idle
        ));
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod repository_lock_tests {
    use super::RepositoryMutationLock;
    use fs2::FileExt;

    #[test]
    fn repository_mutation_lock_guard_is_send_sync_static() {
        fn assert_send_sync_static<T: Send + Sync + 'static>() {}
        assert_send_sync_static::<RepositoryMutationLock>();
    }

    #[test]
    fn blocked_repository_mutation_lock_times_out_and_releases_waiter() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_ops::run_git_for_test(repo.path(), &["init", "--quiet"]).unwrap();
        let first = RepositoryMutationLock::acquire(repo.path()).unwrap();
        let started = phoenix_time::Instant::now();
        let result = RepositoryMutationLock::acquire_with_timeout(
            repo.path(),
            std::time::Duration::from_millis(100),
        );
        let Err((error, _)) = result else {
            panic!("blocked repository lock unexpectedly acquired");
        };
        assert!(error.contains("timed out"), "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        drop(first);
        assert!(RepositoryMutationLock::acquire(repo.path()).is_ok());
    }

    #[test]
    fn repository_mutation_lock_serializes_live_holders() {
        let repo = tempfile::tempdir().unwrap();
        crate::git_ops::run_git_for_test(repo.path(), &["init", "--quiet"]).unwrap();
        let repo_path = repo.path().to_string_lossy().to_string();
        let first = RepositoryMutationLock::acquire(std::path::Path::new(&repo_path)).unwrap();
        let (second, _) = RepositoryMutationLock::open_file(
            std::path::Path::new(&repo_path),
            std::time::Duration::from_secs(30),
        )
        .unwrap();

        let contention = second.try_lock_exclusive().unwrap_err();
        assert_eq!(contention.kind(), std::io::ErrorKind::WouldBlock);
        drop(first);
        second.try_lock_exclusive().unwrap();
        second.unlock().unwrap();
    }
}

fn temporary_creation_branch(cleanup: &crate::db::CreationCleanupJob) -> Option<String> {
    let mode = cleanup.intent.mode.as_deref()?;
    if !matches!(mode, "managed" | "auto") || cleanup.intent.checkout_ref.is_some() {
        return None;
    }
    Some(format!(
        "task-pending-{}",
        cleanup.conversation_id.chars().take(8).collect::<String>()
    ))
}

fn delete_temporary_creation_branch(repo_root: &str, branch: &str) -> Result<(), String> {
    let repo = Path::new(repo_root);
    if crate::git_ops::find_branch_in_worktree_list(repo, branch).is_some() {
        return Err(format!(
            "temporary creation branch '{branch}' remains checked out"
        ));
    }
    let exists = crate::git_ops::run_git(
        repo,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    );
    if exists.is_ok() {
        crate::git_ops::run_git(repo, &["branch", "-D", "--", branch])?;
    }
    Ok(())
}

fn remove_owned_worktree_for_cleanup(repo_root: &str, path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    match phoenix_core::git::detect_git_repo_root(path) {
        Some(detected) => {
            let owning_repo = Path::new(repo_root)
                .canonicalize()
                .map_err(|error| format!("Could not canonicalize repository {repo_root}: {error}"))?
                .to_string_lossy()
                .to_string();
            if detected == owning_repo {
                std::fs::remove_dir_all(path).map_err(|error| {
                    format!(
                        "Could not remove partial worktree {}: {error}",
                        path.display()
                    )
                })?;
            } else {
                validate_existing_worktree(path).map_err(|(message, _)| message)?;
                validate_worktree_belongs_to_repository(repo_root, path)
                    .map_err(|(message, _)| message)?;
                crate::git_ops::run_git(
                    Path::new(repo_root),
                    &["worktree", "remove", "--force", &path.to_string_lossy()],
                )?;
            }
        }
        None => {
            std::fs::remove_dir_all(path).map_err(|error| {
                format!(
                    "Could not remove partial worktree {}: {error}",
                    path.display()
                )
            })?;
        }
    }
    crate::git_ops::drop_missing_worktree_registration(Path::new(repo_root), path);
    Ok(())
}

fn validate_worktree_belongs_to_repository(
    repo_root: &str,
    worktree: &Path,
) -> Result<(), (String, ErrorKind)> {
    let common_dir = |cwd: &Path| {
        crate::git_ops::run_git(
            cwd,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .and_then(|value| {
            Path::new(value.trim())
                .canonicalize()
                .map(|path| path.to_string_lossy().to_string())
                .map_err(|error| format!("could not canonicalize Git common directory: {error}"))
        })
        .map_err(|error| (error, ErrorKind::ServerError))
    };
    let expected = common_dir(Path::new(repo_root))?;
    let actual = common_dir(worktree)?;
    if actual != expected {
        return Err((
            format!(
                "Existing worktree {} belongs to a different repository",
                worktree.display()
            ),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn validate_existing_worktree(path: &Path) -> Result<(), (String, ErrorKind)> {
    let detected = phoenix_core::git::detect_git_repo_root(path).ok_or_else(|| {
        (
            format!(
                "Existing worktree path is not a git worktree: {}",
                path.display()
            ),
            ErrorKind::InvalidRequest,
        )
    })?;
    let expected = path.canonicalize().map_err(|e| {
        (
            format!(
                "Could not canonicalize existing worktree {}: {e}",
                path.display()
            ),
            ErrorKind::ServerError,
        )
    })?;
    let expected = expected.to_string_lossy().to_string();
    if detected != expected {
        return Err((
            format!(
                "Existing worktree path {} resolves to unexpected git root {}",
                path.display(),
                detected
            ),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn deterministic_worktree_path(repo_root: &str, conv_id: &str) -> std::path::PathBuf {
    let root = Path::new(repo_root);
    let anchor = git_common_dir_for_repository_root(root)
        .ok()
        .and_then(|common_dir| {
            let common = PathBuf::from(common_dir);
            if common.file_name().is_some_and(|name| name == ".git") {
                common.parent().map(Path::to_path_buf)
            } else {
                Some(common)
            }
        })
        .unwrap_or_else(|| root.to_path_buf());
    anchor.join(".phoenix").join("worktrees").join(conv_id)
}

fn creation_error_is_retryable(kind: &ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::RateLimit
            | ErrorKind::Network
            | ErrorKind::InvalidResponse
            | ErrorKind::ServerError
            | ErrorKind::TimedOut
    )
}

#[cfg(test)]
mod product_pin_tests {
    use super::strict_product_creation_pin;
    use std::path::Path;

    fn git(path: &Path, args: &[&str]) -> String {
        crate::git_ops::run_git(path, args).expect("git command")
    }

    #[test]
    fn no_origin_pins_only_local_main() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "user.name", "Test"]);
        std::fs::write(dir.path().join("README"), "one").unwrap();
        git(dir.path(), &["add", "README"]);
        git(dir.path(), &["commit", "-m", "initial"]);
        let expected = git(dir.path(), &["rev-parse", "refs/heads/main^{commit}"]);
        assert_eq!(
            strict_product_creation_pin(dir.path()).unwrap(),
            (expected.trim().to_string(), "main".to_string())
        );
    }

    #[test]
    fn no_origin_does_not_fall_back_to_master() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-b", "master"]);
        assert!(strict_product_creation_pin(dir.path()).is_err());
    }

    #[test]
    fn origin_discovery_failure_does_not_fall_back_to_cached_head() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        git(
            dir.path(),
            &["remote", "add", "origin", "/definitely/missing/remote"],
        );
        assert!(strict_product_creation_pin(dir.path()).is_err());
    }
}

#[cfg(test)]
mod model_resolution_tests {
    use super::resolve_creation_model;
    use phoenix_llm::ModelRegistry;

    fn registry() -> ModelRegistry {
        ModelRegistry::new_empty()
    }

    #[test]
    fn ordinary_creation_uses_product_default_not_auxiliary_cheap_model() {
        let registry = ModelRegistry::new(&phoenix_llm::LlmConfig {
            openai_api_key: Some("test-key".into()),
            ..Default::default()
        });
        assert_eq!(
            resolve_creation_model(&registry, None).unwrap(),
            "gpt-6.2-sol"
        );
        assert_ne!(
            registry.cheap_model_id_for_provider("gpt-6.2-sol"),
            "gpt-6.2-sol"
        );
    }

    #[test]
    fn auto_creation_uses_direct_default_without_repository() {
        let registry = registry();
        assert_eq!(
            resolve_creation_model(&registry, None).unwrap(),
            registry.default_model_id()
        );
    }

    #[test]
    fn retired_creation_job_model_resolves_to_current_route() {
        let registry = ModelRegistry::new(&phoenix_llm::LlmConfig {
            openai_api_key: Some("test-key".into()),
            ..Default::default()
        });
        assert_eq!(
            resolve_creation_model(&registry, Some("gpt-5.3-codex")).unwrap(),
            "gpt-6.2-sol"
        );
    }

    #[test]
    fn explicit_model_wins_over_mode_defaults() {
        let registry = registry();
        assert_eq!(
            resolve_creation_model(&registry, Some("mock")).unwrap(),
            "mock"
        );
    }
}

#[cfg(test)]
mod shared_checkout_tests;
