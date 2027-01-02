#[cfg(test)]
static TEST_PUBLICATION_CONTENTION: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(all(test, unix))]
pub(crate) struct PrivateWorkerQualification {
    pub request_id: String,
    pub composition_parent: PathBuf,
    pub interrupt_claim: Option<tokio::sync::oneshot::Sender<()>>,
    pub delivery_wake: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
    pub home: PathBuf,
    pub swap_workspace_before_git: bool,
    pub pause_before_git: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    pub pause_effect: Option<(
        i64,
        &'static str,
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
}

#[cfg(all(test, unix))]
pub(crate) static PRIVATE_WORKER_QUALIFICATION: std::sync::Mutex<
    Option<PrivateWorkerQualification>,
> = std::sync::Mutex::new(None);

use crate::api::handlers::{generate_slug, slugify_label, title_from_text};
use crate::db::{
    ConvMode, ConversationCreationMetadataUpdate, CreationClaimOutcome, ErrorKind, NonEmptyString,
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
use std::sync::Arc;
use std::time::Duration;

#[cfg(unix)]
#[allow(dead_code, reason = "private Project dispatch is not enabled")]
pub(crate) async fn stage_direct_project_member(
    db: &phoenix_db::Database,
    claimed: &phoenix_db::ClaimedProductCreationJob,
) -> Result<(), String> {
    use phoenix_core::domain::product_creation::ProductCreationWorkspace;
    use phoenix_core::work_scope::{AuthorityKind, EnvironmentContext, RuntimeRole, WorkScopeId};

    let job = &claimed.job;
    if job.intent.workspace != ProductCreationWorkspace::UseThisCheckout {
        return Err("Project workspace is not a direct checkout".into());
    }
    let saved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM managed_project_members WHERE request_id=?1)",
    )
    .bind(&job.request_id)
    .fetch_one(db.pool())
    .await
    .map_err(|error| error.to_string())?;
    let destination = if saved {
        db.prepare_or_read_supplied_project_workspace(claimed).await
    } else {
        db.prepare_or_read_direct_project_workspace(claimed).await
    }
    .map_err(|error| error.to_string())?;
    let now = phoenix_time::utc_now();
    let conversation = crate::db::Conversation {
        id: uuid::Uuid::new_v4().to_string(),
        product_conversation_id: job.product_conversation_id.clone(),
        slug: Some(generate_slug()),
        title: (!job.intent.objective.trim().is_empty())
            .then(|| title_from_text(&job.intent.objective)),
        cwd: destination.clone(),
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
        conv_mode: ConvMode::Direct,
        runtime_role: RuntimeRole::User,
        attached_work_scope_id: Some(WorkScopeId::new()),
        desired_base_branch: None,
        message_count: 0,
        transcript_generation: 1,
        seed_parent_id: None,
        seed_label: None,
        continued_in_conv_id: None,
        llm_language: job.intent.llm_language,
        spawned_from_conversation_id: None,
    };
    let input = phoenix_db::ProductCreationPublishInput {
        request_id: job.request_id.clone(),
        claim: claimed.claim.clone(),
        conversation,
        authority_kind: AuthorityKind::Work,
        environment: EnvironmentContext::UnownedCwd { cwd: destination },
        git_publication: None,
    };
    if !db
        .stage_prepared_project(&input)
        .await
        .map_err(|e| e.to_string())?
    {
        return Err("Project staging claim lost".into());
    }
    Ok(())
}

const PRODUCT_CREATION_OWNER_MARKER: &str = "phoenix-product-creation-owner";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagingOwnershipConflict {
    MissingDurableToken,
    ExistingOccupantNotProvablyOwned,
    OwnerMarkerMissing,
    OwnerMarkerMismatch,
    OwnerMarkerUnreadable,
    MissingReservedResource,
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
        StagingOwnershipConflict::MissingReservedResource => {
            "product creation staging cleanup is ambiguous: reserved path is missing; inspect repository registration and ownership evidence"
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectJobKind {
    Standalone,
    Unbound,
    Managed,
}

async fn project_job_kind(
    manager: &RuntimeManager,
    request_id: &str,
) -> Result<ProjectJobKind, String> {
    let classified = sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM managed_project_members m WHERE m.request_id = p.request_id) FROM product_creation_projects p WHERE p.request_id = ?1")
        .bind(request_id)
        .fetch_optional(manager.db().pool())
        .await
        .map_err(|error| error.to_string())?;
    Ok(match classified {
        None => ProjectJobKind::Standalone,
        Some(false) => ProjectJobKind::Unbound,
        Some(true) => ProjectJobKind::Managed,
    })
}

#[allow(clippy::too_many_lines)]
async fn process_claimed_product_creation(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<(), String> {
    use crate::db::ProductCreationProvisioningStage as Stage;
    let project_kind = project_job_kind(manager, &claimed.job.request_id).await?;
    if project_kind == ProjectJobKind::Unbound
        && !manager
            .db()
            .is_private_worker_project(&claimed.job.request_id)
    {
        return Err("unbound Project creation requires private admission".into());
    }
    #[cfg(not(unix))]
    if project_kind == ProjectJobKind::Managed
        || manager
            .db()
            .is_private_worker_project(&claimed.job.request_id)
    {
        return Err("private Project staging is unsupported on this platform".into());
    }
    #[cfg(unix)]
    if project_kind == ProjectJobKind::Managed
        || manager
            .db()
            .is_private_worker_project(&claimed.job.request_id)
    {
        let result = if project_kind == ProjectJobKind::Managed
            && claimed.job.intent.workspace
                == phoenix_core::domain::product_creation::ProductCreationWorkspace::UseThisCheckout
        {
            stage_direct_project_member(manager.db(), claimed).await
        } else {
            let hooks = project_stage_hooks(&claimed.job.request_id);
            Box::pin(stage_parent_first_project(manager, claimed, hooks)).await
        };
        if let Err(error) = &result {
            eprintln!("private worker qualification failed: {error}");
        }
        return result;
    }

    let job = &claimed.job;
    let mut current_stage = job.provisioning_stage;
    checkpoint_product_creation_stage(manager, claimed, &mut current_stage, Stage::ValidateIntent)
        .await?;
    let shared_checkout =
        job.intent.workspace == crate::db::ProductCreationWorkspace::UseThisCheckout;
    let current = manager
        .db()
        .get_product_creation_job(&job.request_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "product creation job disappeared".to_string())?;
    let pinned = current.pin_exact_checkout_oid.is_some();
    if pinned {
        let (root, identity) = manager
            .db()
            .product_creation_source_identity(&job.request_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                "pinned product creation has no source identity; manual recovery required"
                    .to_string()
            })?;
        tokio::task::spawn_blocking(move || {
            phoenix_db::project_root_observation::verify_checkout_identity(
                Path::new(&root),
                &identity,
            )
        })
        .await
        .map_err(|error| format!("source identity check join failed: {error}"))?
        .map_err(|error| format!("pinned source identity requires manual recovery: {error}"))?;
    }
    let cwd = tokio::task::spawn_blocking({
        let cwd = job.intent.cwd.clone();
        let home = manager.runtime_home().to_path_buf();
        move || {
            if pinned && !Path::new(&cwd).is_dir() {
                return Err(format!(
                    "pinned product creation directory is missing; manual recovery required: {cwd}"
                ));
            }
            if shared_checkout {
                if !Path::new(&cwd).is_dir() {
                    return Err(format!(
                        "Use this checkout needs an existing directory, but {cwd} is not one"
                    ));
                }
                crate::conversation_cwd::ensure_product_creation_cwd(&cwd, &home)
            } else {
                crate::conversation_cwd::ensure_product_creation_cwd(&cwd, &home)
            }
            .map(crate::conversation_cwd::ValidConversationCwd::into_raw)
            .map_err(|error| error.to_string())
        }
    })
    .await
    .map_err(|error| format!("directory creation join failed: {error}"))??;
    checkpoint_product_creation_stage(
        manager,
        claimed,
        &mut current_stage,
        Stage::ResolveRepository,
    )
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

    if pinned && repo_root.is_none() {
        return Err("Pinned source repository is no longer available".to_string());
    }
    if shared_checkout && repo_root.is_none() {
        return Err(format!(
            "Use this checkout requires a Git checkout, but {cwd} is not inside one"
        ));
    }

    let (
        effective_cwd,
        conv_mode,
        authority_kind,
        environment,
        logical_base,
        staging_repo,
        staging_oid,
    ) = if let Some(repo_root) = repo_root.filter(|_| !shared_checkout) {
        checkpoint_product_creation_stage(
            manager,
            claimed,
            &mut current_stage,
            Stage::ResolveStartingPin,
        )
        .await?;
        let current = manager
            .db()
            .get_product_creation_job(&job.request_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "product creation job disappeared".to_string())?;
        if current.pin_exact_checkout_oid.is_none() {
            let (oid, base, identity) = tokio::task::spawn_blocking({
                let repo_root = repo_root.clone();
                move || {
                    let path = Path::new(&repo_root);
                    let _lock = RepositoryMutationLock::acquire(path).map_err(|error| error.0)?;
                    let identity = phoenix_db::project_root_observation::checkout_identity(path)?;
                    let (oid, base) = strict_product_creation_pin_locked(path)?;
                    phoenix_db::project_root_observation::verify_checkout_identity(
                        path, &identity,
                    )?;
                    Ok::<_, String>((oid, base, identity))
                }
            })
            .await
            .map_err(|error| format!("starting-pin join failed: {error}"))??;
            if !manager
                .db()
                .pin_product_creation_with_source(
                    &job.request_id,
                    &claimed.claim,
                    &oid,
                    &base,
                    &repo_root,
                    &identity,
                )
                .await
                .map_err(|error| error.to_string())?
            {
                return Err("product creation pin claim was lost or already pinned".to_string());
            }
        }
        let persisted = manager
            .db()
            .get_product_creation_job(&job.request_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "product creation job disappeared".to_string())?;
        let (source_root, source_identity) = manager
            .db()
            .product_creation_source_identity(&job.request_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                "pinned product creation has no source identity; manual recovery required"
                    .to_string()
            })?;
        if source_root != repo_root {
            return Err("pinned source repository path changed".to_string());
        }
        phoenix_db::project_root_observation::verify_checkout_identity(
            Path::new(&repo_root),
            &source_identity,
        )
        .map_err(|error| format!("pinned source identity requires manual recovery: {error}"))?;
        let oid = persisted
            .pin_exact_checkout_oid
            .ok_or_else(|| "persisted pin lacked OID".to_string())?;
        let logical_base = persisted
            .pin_logical_base
            .ok_or_else(|| "persisted pin lacked logical base".to_string())?;
        checkpoint_product_creation_stage(
            manager,
            claimed,
            &mut current_stage,
            Stage::MaterializeWorktree,
        )
        .await?;
        let reservation_id = format!("{}:worktree", job.request_id);
        let existing_reservation = manager
            .db()
            .get_product_creation_resource_reservations(&job.request_id)
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|reservation| reservation.id == reservation_id);
        let replaying_reservation = existing_reservation.is_some();
        let legacy_path =
            deterministic_worktree_path(&repo_root, job.product_conversation_id.as_str());
        let (planned_path, legacy) = if let Some(reservation) = existing_reservation {
            if reservation.repository_identity != repo_root {
                return Err("persisted worktree reservation names a different repository".into());
            }
            let path = PathBuf::from(reservation.resource_identity);
            if path == legacy_path {
                (path, true)
            } else {
                let expected = external_managed_worktree_path(
                    manager.runtime_home(),
                    Path::new(&repo_root),
                    job.product_conversation_id.as_str(),
                )?;
                if path != expected {
                    return Err(
                        "persisted worktree path does not match the current or legacy allocation"
                            .into(),
                    );
                }
                (path, false)
            }
        } else {
            (
                external_managed_worktree_path(
                    manager.runtime_home(),
                    Path::new(&repo_root),
                    job.product_conversation_id.as_str(),
                )?,
                false,
            )
        };
        if planned_path.to_str().is_none() {
            return Err("worktree path is not valid UTF-8".to_string());
        }
        if !replaying_reservation {
            ensure_workspace_parent_absent(&planned_path)?;
        }
        let reserved = manager
            .db()
            .reserve_product_creation_resource(
                &reservation_id,
                &job.request_id,
                &claimed.claim,
                &repo_root,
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
                &repo_root,
                &oid,
            )
            .await
            .map_err(|error| error.to_string())?
        {
            return Err("product creation staging claim was lost".to_string());
        }
        let materialization_lock = tokio::task::spawn_blocking({
            let repo_root = repo_root.clone();
            move || RepositoryMutationLock::acquire(Path::new(&repo_root)).map_err(|error| error.0)
        })
        .await
        .map_err(|error| format!("repository lock acquisition join failed: {error}"))??;
        phoenix_db::project_root_observation::verify_checkout_identity(
            Path::new(&repo_root),
            &source_identity,
        )
        .map_err(|error| format!("pinned source identity requires manual recovery: {error}"))?;
        let had_durable_ownership =
            reservation.ownership_token.is_some() || reservation.status == "present";
        let persisted_ownership_token = reservation.ownership_token.clone();
        let ownership_token = persisted_ownership_token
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
            return Err(
                "product creation claim was lost before materializing worktree".to_string(),
            );
        }
        let persisted_ownership_token = Some(ownership_token.clone());
        let recorded_worktree_identity = manager
            .db()
            .product_creation_worktree_identity(&reservation.id)
            .await
            .map_err(|error| error.to_string())?;
        let (worktree, ownership_token, new_identity) = tokio::task::spawn_blocking({
            let repo_root = repo_root.clone();
            let oid = oid.clone();
            let path = planned_path.clone();
            let home = manager.runtime_home().to_path_buf();
            let key = job.product_conversation_id.to_string();
            move || {
                let _lock = materialization_lock;
                if !legacy
                    && external_managed_worktree_path(&home, Path::new(&repo_root), &key)? != path
                {
                    return Err("external workspace path changed before materialization".into());
                }
                let already_present = path.try_exists().map_err(|error| {
                    format!("could not inspect staging path {}: {error}", path.display())
                })?;
                let ownership_token = if already_present {
                    if !replaying_reservation {
                        return Err("new worktree path already exists".into());
                    }
                    let identity = recorded_worktree_identity.as_ref().ok_or_else(|| {
                        "existing worktree lacked recorded identity; manual recovery required"
                            .to_string()
                    })?;
                    phoenix_db::project_root_observation::verify_checkout_identity(&path, identity)
                        .map_err(|error| {
                            format!("worktree identity requires manual recovery: {error}")
                        })?;
                    verify_existing_product_creation_staging(
                        &repo_root,
                        &path,
                        &oid,
                        persisted_ownership_token.as_deref(),
                    )?
                } else {
                    if legacy || had_durable_ownership || replaying_reservation {
                        return Err(
                            "missing replayed worktree reservation requires manual recovery".into(),
                        );
                    }
                    let workspace = path
                        .parent()
                        .ok_or_else(|| "worktree path lacked parent".to_string())?;
                    let ancestors = workspace
                        .parent()
                        .ok_or_else(|| "workspace path lacked parent".to_string())?;
                    std::fs::create_dir_all(ancestors).map_err(|error| error.to_string())?;
                    if external_managed_worktree_path(&home, Path::new(&repo_root), &key)? != path {
                        return Err("external workspace path changed before materialization".into());
                    }
                    create_workspace_parent(workspace)?;
                    run_git_with_timeout(
                        Path::new(&repo_root),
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
                let identity = if already_present {
                    None
                } else {
                    Some(phoenix_db::project_root_observation::checkout_identity(
                        &path,
                    )?)
                };
                Ok::<_, String>((
                    path.to_string_lossy().to_string(),
                    ownership_token,
                    identity,
                ))
            }
        })
        .await
        .map_err(|error| format!("worktree materialization join failed: {error}"))??;
        if let Some(identity) = new_identity {
            if !manager
                .db()
                .record_product_creation_worktree_identity(
                    &reservation.id,
                    &claimed.claim,
                    &identity,
                )
                .await
                .map_err(|error| error.to_string())?
            {
                return Err(
                    "product creation claim was lost before recording worktree identity".into(),
                );
            }
        }
        let non_empty = NonEmptyString::new(worktree.clone())
            .map_err(|_| "materialized worktree path was empty".to_string())?;
        if reservation.status == "reserved" {
            let present = manager
                .db()
                .mark_product_creation_resource_present(
                    &job.request_id,
                    &claimed.claim,
                    &planned_path.to_string_lossy(),
                    &ownership_token,
                    phoenix_time::utc_now(),
                )
                .await
                .map_err(|error| error.to_string())?;
            if !present {
                return Err(
                    "product creation claim was lost after materializing worktree".to_string(),
                );
            }
        }
        (
            worktree.clone(),
            ConvMode::DetachedProductCreation {
                worktree_path: non_empty,
                base_branch: NonEmptyString::new(logical_base.clone())
                    .map_err(|_| "logical base was empty".to_string())?,
            },
            phoenix_core::work_scope::AuthorityKind::RestrictedExplore,
            phoenix_core::work_scope::EnvironmentContext::AllocatedWorktree {
                cwd: worktree.clone(),
                worktree_path: worktree,
                branch_name: None,
                base_branch: Some(logical_base.clone()),
            },
            Some(logical_base),
            Some(repo_root),
            Some(oid),
        )
    } else {
        let reservations = manager
            .db()
            .get_product_creation_resource_reservations(&job.request_id)
            .await
            .map_err(|error| error.to_string())?;
        if reservations
            .iter()
            .any(|reservation| reservation.status != "released")
        {
            return Err("cannot publish direct conversation with an active worktree reservation; inspect the recorded repository and ownership evidence".to_string());
        }
        checkpoint_product_creation_stage(
            manager,
            claimed,
            &mut current_stage,
            Stage::ResolveStartingPin,
        )
        .await?;
        checkpoint_product_creation_stage(
            manager,
            claimed,
            &mut current_stage,
            Stage::MaterializeWorktree,
        )
        .await?;
        (
            cwd.clone(),
            ConvMode::Direct,
            phoenix_core::work_scope::AuthorityKind::Direct,
            phoenix_core::work_scope::EnvironmentContext::UnownedCwd { cwd },
            None,
            None,
            None,
        )
    };

    checkpoint_product_creation_stage(
        manager,
        claimed,
        &mut current_stage,
        Stage::FinalizeAttachments,
    )
    .await?;

    let product_id = job.product_conversation_id.clone();
    let conversation_id = uuid::Uuid::new_v4().to_string();
    let scope_id = phoenix_core::work_scope::WorkScopeId::new();
    let now = phoenix_time::utc_now();
    let conversation = crate::db::Conversation {
        id: conversation_id.clone(),
        product_conversation_id: product_id.clone(),
        slug: Some(generate_slug()),
        title: (!job.intent.objective.trim().is_empty())
            .then(|| title_from_text(&job.intent.objective)),
        cwd: effective_cwd,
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
        conv_mode,
        runtime_role: phoenix_core::work_scope::RuntimeRole::User,
        attached_work_scope_id: Some(scope_id),
        desired_base_branch: logical_base,
        message_count: 0,
        transcript_generation: 1,
        seed_parent_id: None,
        seed_label: None,
        continued_in_conv_id: None,

        llm_language: job.intent.llm_language,
        spawned_from_conversation_id: None,
    };
    let git_publication =
        staging_repo
            .zip(staging_oid)
            .map(|(repository_root, exact_checkout_oid)| {
                crate::db::ProductCreationGitPublicationFacts {
                    exact_checkout_oid,
                    repository_root,
                }
            });
    checkpoint_product_creation_stage(manager, claimed, &mut current_stage, Stage::CommitMetadata)
        .await?;
    let publication = crate::db::ProductCreationPublishInput {
        request_id: job.request_id.clone(),
        claim: claimed.claim.clone(),
        conversation,
        authority_kind,
        environment,
        git_publication,
    };
    #[cfg(test)]
    let force_contention = TEST_PUBLICATION_CONTENTION
        .lock()
        .unwrap()
        .take_if(|request| request == &job.request_id)
        .is_some();
    #[cfg(not(test))]
    let force_contention = false;
    let result = if force_contention {
        Err(crate::db::DbError::CreationCustodyContended)
    } else {
        manager
            .db()
            .publish_product_creation_atomically(&publication)
            .await
    };
    let published = match result {
        Ok(published) => published,
        Err(crate::db::DbError::CreationCustodyContended) => {
            match manager
                .db()
                .defer_contended_product_creation(
                    &job.request_id,
                    &claimed.claim,
                    product_creation_now(manager),
                )
                .await
            {
                Ok(deferred) => {
                    tracing::debug!(request_id = %job.request_id, deferred, "publication preflight contended; yielding for retry");
                }
                Err(error) => {
                    tracing::warn!(request_id = %job.request_id, %error, "could not defer contended publication; preserving claim for expiry");
                }
            }
            return Ok(());
        }
        Err(error) => return Err(error.to_string()),
    };
    if !published {
        return Err("product creation publication claim was lost".to_string());
    }
    let delivery = manager
        .db()
        .get_product_creation_job(&job.request_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "published product creation job disappeared".to_string())?;
    let claimed = crate::db::ClaimedProductCreationJob {
        claim: claimed.claim.clone(),
        job: delivery,
    };
    Box::pin(deliver_product_creation_objective_inner(manager, &claimed)).await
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
            #[cfg(all(test, unix))]
            observe_contention_persistence_error(claimed, &db_error);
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

#[cfg(all(test, unix))]
pub(crate) struct FinalizedProjectQualification {
    request_id: String,
    conversation_id: String,
    file_edit: bool,
}

#[cfg(all(test, unix))]
impl FinalizedProjectQualification {
    pub(super) fn into_selection(self) -> (String, String, bool) {
        (self.request_id, self.conversation_id, self.file_edit)
    }
}

#[cfg(all(test, unix))]
pub(crate) async fn select_published_project_qualification(
    manager: &Arc<RuntimeManager>,
    request_id: &str,
) -> Result<FinalizedProjectQualification, String> {
    let job = manager
        .db()
        .get_product_creation_job(request_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Project job missing")?;
    if job.status != "published" {
        return Err("Project member is not published".into());
    }
    let conversation_id = job
        .published_conversation_id
        .ok_or("published member missing")?;
    let workspace = manager
        .db()
        .verify_published_project_workspace_for_qualification(request_id)
        .await
        .map_err(|e| e.to_string())?;
    let conversation = manager
        .db()
        .get_conversation(&conversation_id)
        .await
        .map_err(|e| e.to_string())?;
    if conversation.cwd != workspace {
        return Err("published Project workspace differs from conversation".into());
    }
    Ok(FinalizedProjectQualification {
        request_id: request_id.to_owned(),
        conversation_id,
        file_edit: true,
    })
}

#[cfg(unix)]
#[allow(dead_code, reason = "private Project dispatch is not enabled")]
pub(crate) async fn start_direct_project_member(
    manager: &Arc<RuntimeManager>,
    project_id: &str,
    request_id: &str,
) -> Result<(String, Result<crate::runtime::SteeringWakeOutcome, String>), String> {
    let conversation_id = create_direct_project_member(manager, project_id, request_id).await?;
    let wake = manager
        .wake_private_direct_project(&conversation_id, request_id)
        .await;
    Ok((conversation_id, wake))
}

#[cfg(unix)]
#[allow(dead_code, reason = "private Project dispatch is not enabled")]
pub(crate) async fn create_direct_project_member(
    manager: &Arc<RuntimeManager>,
    project_id: &str,
    request_id: &str,
) -> Result<String, String> {
    let direct: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id=?1 AND project_id=?2 AND git_policy='direct')")
        .bind(request_id).bind(project_id).fetch_one(manager.db().pool()).await.map_err(|e| e.to_string())?;
    if !direct {
        return Err("direct Project request not found".into());
    }
    let worker = uuid::Uuid::new_v4().to_string();
    loop {
        let job = manager
            .db()
            .get_product_creation_job(request_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Project job missing")?;
        match job.status.as_str() {
            "published" => {
                let conversation_id = job
                    .published_conversation_id
                    .ok_or("published member missing")?;
                let workspace = manager
                    .db()
                    .verify_published_direct_project_workspace(request_id)
                    .await
                    .map_err(|e| e.to_string())?;
                let member = manager
                    .db()
                    .get_conversation(&conversation_id)
                    .await
                    .map_err(|e| e.to_string())?;
                if member.cwd != workspace {
                    return Err("published Project workspace differs from conversation".into());
                }
                return Ok(conversation_id);
            }
            "accepted" | "claimed" | "retry_scheduled" => {
                let token = uuid::Uuid::new_v4().to_string();
                let claimed = manager
                    .db()
                    .claim_project_product_creation(
                        request_id,
                        &worker,
                        &token,
                        product_creation_now(manager),
                        chrono::Duration::seconds(30),
                    )
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("Project creation is not claimable")?;
                run_product_creation_until_closed(manager, &claimed, async {
                    if let Err(error) = stage_direct_project_member(manager.db(), &claimed).await {
                        if fence_incomplete_supplied_preparation(manager, request_id, &claimed.claim).await? {
                            return Err("Supplied Project preparation requires manual recovery; existing resources were preserved".into());
                        }
                        let retry = manager.db().schedule_product_creation_retry(
                            request_id, &claimed.claim, &error, product_creation_now(manager),
                        ).await.map_err(|e| e.to_string())?;
                        if retry {
                            return Err(format!("Project preparation failed and retry was recorded: {error}"));
                        }
                        return Err(format!("Project preparation requires claim or workspace recovery; existing workspace was preserved: {error}"));
                    }
                    Ok(())
                }).await?;
            }
            "delivery_pending" => {
                if let Some(retry_at) = job.delivery_retry_at {
                    if let Ok(delay) = (retry_at - product_creation_now(manager)).to_std() {
                        phoenix_time::timer::sleep(delay).await;
                    }
                }
                let token = uuid::Uuid::new_v4().to_string();
                let claimed = manager
                    .db()
                    .claim_direct_project_delivery(
                        request_id,
                        &worker,
                        &token,
                        chrono::Duration::seconds(30),
                    )
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("Project delivery is not claimable")?;
                run_product_creation_until_closed(manager, &claimed, async {
                    if let Err(error) =
                        deliver_direct_project_objective(manager, &claimed, false).await
                    {
                        return Err(
                            persist_retryable_delivery_failure(manager, &claimed, &error).await?,
                        );
                    }
                    Ok(())
                })
                .await?;
            }
            _ => return Err(format!("Project request is not runnable: {}", job.status)),
        }
    }
}

#[cfg(all(test, unix))]
pub(crate) static MANAGED_RETRY_PROBE: std::sync::Mutex<Option<(String, i64)>> =
    std::sync::Mutex::new(None);

#[cfg(all(test, unix))]
pub(crate) static MANAGED_EXHAUSTION_PROBE: std::sync::Mutex<Option<(String, Vec<i64>)>> =
    std::sync::Mutex::new(None);

#[cfg(all(test, unix))]
pub(crate) struct ManagedContentionProbe {
    pub request_id: String,
    pub ready: tokio::sync::mpsc::UnboundedSender<i64>,
    pub proceed: tokio::sync::Semaphore,
    pub finished: tokio::sync::mpsc::UnboundedSender<(i64, bool)>,
    pub persistence_errors: tokio::sync::mpsc::UnboundedSender<(i64, Option<String>)>,
}

#[cfg(all(test, unix))]
pub(crate) static MANAGED_CONTENTION_PROBE: std::sync::Mutex<
    Option<std::sync::Arc<ManagedContentionProbe>>,
> = std::sync::Mutex::new(None);

#[cfg(all(test, unix))]
fn observe_contention_persistence_error(
    claimed: &crate::db::ClaimedProductCreationJob,
    error: &crate::db::DbError,
) {
    let code = match error {
        crate::db::DbError::Sqlx(sqlx::Error::Database(error)) => {
            error.code().map(std::borrow::Cow::into_owned)
        }
        _ => None,
    };
    if let Some(probe) = MANAGED_CONTENTION_PROBE
        .lock()
        .unwrap()
        .as_ref()
        .filter(|probe| probe.request_id == claimed.job.request_id)
    {
        let _ = probe
            .persistence_errors
            .send((claimed.claim.generation, code));
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn control_contention_heartbeats(
    manager: &RuntimeManager,
) -> tokio::sync::mpsc::UnboundedSender<()> {
    let (heartbeats, ticks) = tokio::sync::mpsc::unbounded_channel();
    let (renewed, _renewals) = tokio::sync::mpsc::unbounded_channel();
    *manager.product_creation_claim_guard_policy.lock().unwrap() = Some(ClaimGuardPolicy {
        heartbeats: Arc::new(tokio::sync::Mutex::new(ticks)),
        renewed,
    });
    heartbeats
}

#[cfg(unix)]
#[derive(PartialEq, Eq)]
enum DirectDeliveryOutcome {
    Delivered,
    RetryScheduled,
}

#[cfg(unix)]
async fn settle_exhausted_managed_delivery(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<DirectDeliveryOutcome, String> {
    match manager
        .db()
        .settle_exhausted_managed_delivery(claimed)
        .await
        .map_err(|error| {
            #[cfg(test)]
            observe_contention_persistence_error(claimed, &error);
            error.to_string()
        })? {
        crate::db::ManagedDeliverySettlement::Published => Ok(DirectDeliveryOutcome::Delivered),
        crate::db::ManagedDeliverySettlement::Exhausted
        | crate::db::ManagedDeliverySettlement::Ambiguous => {
            Ok(DirectDeliveryOutcome::RetryScheduled)
        }
        crate::db::ManagedDeliverySettlement::ClaimLost => {
            Err("managed delivery exhaustion lost its claim".into())
        }
    }
}

#[allow(clippy::too_many_lines)]
#[cfg(unix)]
async fn deliver_direct_project_objective(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    retry_busy: bool,
) -> Result<DirectDeliveryOutcome, String> {
    let job = &claimed.job;
    let conversation_id = job
        .published_conversation_id
        .as_deref()
        .ok_or("missing staged conversation")?;
    let reconciliation_only = retry_busy
        && manager
            .db()
            .managed_delivery_reconciliation_only(claimed)
            .await
            .map_err(|error| error.to_string())?;
    if reconciliation_only {
        return settle_exhausted_managed_delivery(manager, claimed).await;
    }
    manager
        .db()
        .verify_project_workspace_for_delivery(&job.request_id, &claimed.claim)
        .await
        .map_err(|error| error.to_string())?;
    if complete_already_accepted_product_creation_delivery(manager, claimed, conversation_id)
        .await?
    {
        return Ok(DirectDeliveryOutcome::Delivered);
    }
    let intent = job.intent.live_intent().map_err(str::to_string)?;
    let expanded = expand_product_creation_objective(
        manager,
        conversation_id,
        &intent.objective,
        &intent.origin,
    )
    .await?;
    let entry = crate::state_machine::event::SteerEntry {
        origin: intent.origin.input_origin(),
        text: expanded.display_text,
        llm_text: expanded.llm_text,
        images: intent
            .images
            .iter()
            .map(|image| crate::db::ImageData {
                data: image.data.clone(),
                media_type: image.media_type.clone(),
            })
            .collect(),
        files: Vec::new(),
        message_id: job.request_id.clone(),
        user_agent: None,
        skill_invocation: expanded.skill_invocation,
    };
    manager
        .db()
        .verify_project_workspace_for_delivery(&job.request_id, &claimed.claim)
        .await
        .map_err(|e| e.to_string())?;
    #[cfg(test)]
    let injected_exhaustion = retry_busy && {
        let mut probe = MANAGED_EXHAUSTION_PROBE.lock().unwrap();
        if let Some((request, generations)) = probe.as_mut() {
            if request == &job.request_id {
                generations.push(claimed.claim.generation);
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    #[cfg(test)]
    let injected_busy = injected_exhaustion
        || (retry_busy
            && intent.objective == "Analyze the managed Project journey."
            && std::env::var_os("PHOENIX_MANAGED_PROJECT_BROWSER_QUALIFY").is_some()
            && {
                let mut probe = MANAGED_RETRY_PROBE.lock().unwrap();
                if probe.is_none() {
                    *probe = Some((job.request_id.clone(), claimed.claim.generation));
                    true
                } else {
                    false
                }
            });
    #[cfg(not(test))]
    let injected_busy = false;
    #[cfg(test)]
    let contention_probe = MANAGED_CONTENTION_PROBE
        .lock()
        .unwrap()
        .as_ref()
        .filter(|probe| probe.request_id == job.request_id)
        .cloned();
    #[cfg(test)]
    if let Some(probe) = &contention_probe {
        let _ = probe.ready.send(claimed.claim.generation);
        probe
            .proceed
            .acquire()
            .await
            .map_err(|error| error.to_string())?
            .forget();
    }
    let append_result = if injected_busy {
        Err(crate::db::DbError::ProductCreationDeliveryBeginBusy)
    } else {
        manager
            .db()
            .append_product_creation_steering_entry(
                claimed,
                &entry,
                &format!("product-create:{}", job.request_id),
            )
            .await
    };
    match append_result {
        Ok(_) => {}
        Err(crate::db::DbError::ProductCreationDeliveryBeginBusy) if retry_busy => {
            let result = if job.delivery_attempt_count
                >= crate::db::PRODUCT_CREATION_MAX_DELIVERY_ATTEMPTS
            {
                settle_exhausted_managed_delivery(manager, claimed).await
            } else {
                persist_retryable_delivery_failure(
                    manager,
                    claimed,
                    "database busy before objective acceptance",
                )
                .await
                .map(|_| DirectDeliveryOutcome::RetryScheduled)
            };
            #[cfg(test)]
            if let Some(probe) = &contention_probe {
                let _ = probe
                    .finished
                    .send((claimed.claim.generation, result.is_err()));
            }
            return result;
        }
        Err(error) => return Err(error.to_string()),
    }
    if !complete_already_accepted_product_creation_delivery(manager, claimed, conversation_id)
        .await?
    {
        return Err("durable objective acceptance not found".into());
    }
    Ok(DirectDeliveryOutcome::Delivered)
}

#[cfg(all(test, unix))]
pub(crate) async fn stage_project_qualification_objective(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<FinalizedProjectQualification, String> {
    let job = &claimed.job;
    let conversation_id = job
        .published_conversation_id
        .as_deref()
        .ok_or("missing staged conversation")?;
    manager
        .db()
        .verify_project_workspace_for_delivery(&job.request_id, &claimed.claim)
        .await
        .map_err(|e| e.to_string())?;
    if complete_already_accepted_product_creation_delivery(manager, claimed, conversation_id)
        .await?
    {
        return Ok(FinalizedProjectQualification {
            request_id: job.request_id.clone(),
            conversation_id: conversation_id.to_owned(),
            file_edit: false,
        });
    }
    let intent = job.intent.live_intent().map_err(str::to_string)?;
    let expanded = expand_product_creation_objective(
        manager,
        conversation_id,
        &intent.objective,
        &intent.origin,
    )
    .await?;
    let entry = crate::state_machine::event::SteerEntry {
        origin: intent.origin.input_origin(),
        text: expanded.display_text,
        llm_text: expanded.llm_text,
        images: intent
            .images
            .iter()
            .map(|image| crate::db::ImageData {
                data: image.data.clone(),
                media_type: image.media_type.clone(),
            })
            .collect(),
        files: Vec::new(),
        message_id: job.request_id.clone(),
        user_agent: None,
        skill_invocation: expanded.skill_invocation,
    };
    manager
        .db()
        .verify_project_workspace_for_delivery(&job.request_id, &claimed.claim)
        .await
        .map_err(|e| e.to_string())?;
    manager
        .db()
        .append_product_creation_steering_entry(
            claimed,
            &entry,
            &format!("product-create:{}", job.request_id),
        )
        .await
        .map_err(|e| e.to_string())?;
    let mut successor = claimed.clone();
    successor.claim.generation += 1;
    successor.claim.token.push_str("-successor");
    let replaced = phoenix_db::list_write::query("UPDATE product_creation_jobs SET claim_generation = ?1, claim_token = ?2 WHERE request_id = ?3 AND status = 'delivery_pending' AND claim_generation = ?4 AND claim_worker_id = ?5 AND claim_token = ?6 AND claim_lease_until_unix_micros > ?7")
        .bind(successor.claim.generation).bind(&successor.claim.token).bind(&job.request_id)
        .bind(claimed.claim.generation).bind(&claimed.claim.worker_id).bind(&claimed.claim.token)
        .bind(phoenix_time::utc_now().timestamp_micros()).execute(manager.db().pool()).await.map_err(|e| e.to_string())?;
    if replaced.rows_affected() != 1 {
        return Err("qualification claim could not be superseded".into());
    }
    if complete_already_accepted_product_creation_delivery(manager, claimed, conversation_id)
        .await
        .is_ok()
    {
        return Err("superseded claim completed an accepted objective".into());
    }
    let pending = manager
        .db()
        .get_product_creation_job(&job.request_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Project job missing")?;
    let member = manager
        .db()
        .get_conversation(conversation_id)
        .await
        .map_err(|e| e.to_string())?;
    if pending.status != "delivery_pending" || !member.archived {
        return Err("superseded claim exposed the pending member".into());
    }
    if !complete_already_accepted_product_creation_delivery(manager, &successor, conversation_id)
        .await?
    {
        return Err("durable objective acceptance not found".into());
    }
    Ok(FinalizedProjectQualification {
        request_id: job.request_id.clone(),
        conversation_id: conversation_id.to_owned(),
        file_edit: false,
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) async fn publish_managed_without_wake_for_test(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<(), String> {
    if deliver_direct_project_objective(manager, claimed, false).await?
        != DirectDeliveryOutcome::Delivered
    {
        return Err("managed objective not delivered".into());
    }
    Ok(())
}

async fn deliver_product_creation_objective(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<(), String> {
    let project_kind = project_job_kind(manager, &claimed.job.request_id).await?;
    if project_kind == ProjectJobKind::Unbound
        && !manager
            .db()
            .is_private_worker_project(&claimed.job.request_id)
    {
        return Err("unbound Project delivery requires private admission".into());
    }
    #[cfg(unix)]
    if project_kind == ProjectJobKind::Managed {
        return run_product_creation_until_closed(manager, claimed, async {
            if deliver_direct_project_objective(manager, claimed, true).await?
                == DirectDeliveryOutcome::RetryScheduled
            {
                return Ok(());
            }
            let id = claimed
                .job
                .published_conversation_id
                .as_deref()
                .ok_or("missing staged conversation")?;
            manager
                .wake_managed_project(id, &claimed.job.request_id)
                .await?;
            Ok(())
        })
        .await;
    }
    #[cfg(not(unix))]
    if project_kind == ProjectJobKind::Managed {
        return Err("managed Project delivery is unsupported on this platform".into());
    }
    #[cfg(not(all(test, unix)))]
    if manager
        .db()
        .is_private_worker_project(&claimed.job.request_id)
    {
        return Err("private Project delivery is unsupported in this configuration".into());
    }
    #[cfg(all(test, unix))]
    if manager
        .db()
        .is_private_worker_project(&claimed.job.request_id)
    {
        return run_product_creation_until_closed(manager, claimed, async {
            let result = async {
                deliver_direct_project_objective(manager, claimed, false).await?;
                let id = claimed
                    .job
                    .published_conversation_id
                    .as_deref()
                    .ok_or("missing staged conversation")?;
                manager
                    .wake_private_worker_project(id, &claimed.job.request_id)
                    .await?;
                Ok(())
            }
            .await;
            let signal = PRIVATE_WORKER_QUALIFICATION
                .lock()
                .unwrap()
                .as_mut()
                .filter(|config| config.request_id == claimed.job.request_id)
                .and_then(|config| config.delivery_wake.take());
            if let Some(signal) = signal {
                let _ = signal.send(result.clone());
            }
            result
        })
        .await;
    }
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

async fn cleanup_source_identity_is_valid(
    manager: &Arc<RuntimeManager>,
    request_id: &str,
    claim: &crate::db::ProductCreationClaim,
    provisioning_error: &str,
) -> Result<bool, String> {
    let current = manager
        .db()
        .get_product_creation_job(request_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "product creation job disappeared".to_string())?;
    if current.pin_exact_checkout_oid.is_some() {
        let source = manager
            .db()
            .product_creation_source_identity(request_id)
            .await
            .map_err(|error| error.to_string())?;
        let source_is_valid = source.as_ref().is_some_and(|(root, identity)| {
            phoenix_db::project_root_observation::verify_checkout_identity(
                Path::new(root),
                identity,
            )
            .is_ok()
        });
        if !source_is_valid {
            let reason = format!(
                "{provisioning_error}; pinned source identity unavailable or changed; inspect the recorded source, Git directories, reservation and ownership evidence before manual recovery"
            );
            if !manager
                .db()
                .mark_product_creation_cleanup_ambiguous(
                    request_id,
                    claim,
                    &reason,
                    phoenix_time::utc_now(),
                )
                .await
                .map_err(|error| error.to_string())?
            {
                return Err(
                    "could not fence ambiguous source identity after creation failure".into(),
                );
            }
            return Ok(false);
        }
    }
    Ok(true)
}

async fn fence_incomplete_supplied_preparation(
    manager: &Arc<RuntimeManager>,
    request_id: &str,
    claim: &crate::db::ProductCreationClaim,
) -> Result<bool, String> {
    let incomplete: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM project_supplied_preparations WHERE request_id = ?1 AND ((parent_identity IS NULL AND custody_identity IS NULL) OR (parent_identity IS NOT NULL AND directory_identity IS NULL)))",
    ).bind(request_id).fetch_one(manager.db().pool()).await.map_err(|error| error.to_string())?;
    if !incomplete {
        return Ok(false);
    }
    let diagnostic = "Supplied Project preparation was interrupted before its workspace identity was recorded. Phoenix cannot safely retry or remove the uncertain resources. Inspect the recorded preparation and its destination, resolve it manually, and start a new request; the supplied checkouts were not reset.";
    if !manager
        .db()
        .mark_product_creation_cleanup_ambiguous(
            request_id,
            claim,
            diagnostic,
            phoenix_time::utc_now(),
        )
        .await
        .map_err(|error| error.to_string())?
    {
        return Err("could not fence interrupted supplied preparation".into());
    }
    Ok(true)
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
    if fence_incomplete_supplied_preparation(manager, request_id, claim).await? {
        return Ok(());
    }
    if !cleanup_source_identity_is_valid(manager, request_id, claim, provisioning_error).await? {
        return Ok(());
    }
    let reservations = manager
        .db()
        .get_product_creation_resource_reservations(request_id)
        .await
        .map_err(|error| error.to_string())?;
    if reservations
        .iter()
        .any(|reservation| reservation.status != "released")
    {
        let diagnostic = format!(
            "creation failed ({provisioning_error}) with a retained worktree reservation; inspect the recorded repository, path, registration and ownership evidence before recovery"
        );
        if !manager
            .db()
            .mark_product_creation_cleanup_ambiguous(
                request_id,
                claim,
                &diagnostic,
                phoenix_time::utc_now(),
            )
            .await
            .map_err(|error| error.to_string())?
        {
            return Err(
                "could not fence ambiguous worktree reservation after creation failure".into(),
            );
        }
        return Ok(());
    }
    let cleaned = cleanup_unpublished_product_staging(manager, cleanup_job, None).await;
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
    cleanup_unpublished_product_staging_path_with_hook(
        staging_path,
        staging_repo_root,
        ownership_token,
        || {},
    )
    .await
}

async fn cleanup_unpublished_product_staging_path_with_hook(
    staging_path: Option<&str>,
    staging_repo_root: Option<&str>,
    ownership_token: Option<&str>,
    before_lock: impl FnOnce() + Send + 'static,
) -> Result<Result<StagingCleanupOutcome, String>, tokio::task::JoinError> {
    cleanup_unpublished_product_staging_path_with_source(
        staging_path,
        staging_repo_root,
        ownership_token,
        None,
        None,
        before_lock,
    )
    .await
}

#[allow(clippy::too_many_lines)]
async fn cleanup_unpublished_product_staging_path_with_source(
    staging_path: Option<&str>,
    staging_repo_root: Option<&str>,
    ownership_token: Option<&str>,
    source_identity: Option<phoenix_db::project_root_observation::CheckoutIdentity>,
    worktree_identity: Option<phoenix_db::project_root_observation::CheckoutIdentity>,
    before_lock: impl FnOnce() + Send + 'static,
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
        before_lock();
        let _lock = match RepositoryMutationLock::acquire(Path::new(&repo_root)) {
            Ok(lock) => lock,
            Err((_, _))
                if missing_repository_and_resource(Path::new(&repo_root), Path::new(&path)) =>
            {
                return Ok(StagingCleanupOutcome::OwnershipConflict(
                    StagingOwnershipConflict::MissingReservedResource,
                ));
            }
            Err((message, _)) => return Err(message),
        };
        if let Some(identity) = source_identity.as_ref() {
            phoenix_db::project_root_observation::verify_checkout_identity(
                Path::new(&repo_root),
                identity,
            )
            .map_err(|error| format!("pinned source identity requires manual recovery: {error}"))?;
        }
        match path.try_exists() {
            Ok(false) => {
                return Ok(StagingCleanupOutcome::OwnershipConflict(
                    StagingOwnershipConflict::MissingReservedResource,
                ));
            }
            Ok(true) => {}
            Err(error) => {
                return Err(format!(
                    "could not inspect product creation staging path {}: {error}",
                    path.display()
                ));
            }
        }
        if let Some(identity) = worktree_identity.as_ref() {
            phoenix_db::project_root_observation::verify_checkout_identity(&path, identity)
                .map_err(|error| format!("worktree identity requires manual recovery: {error}"))?;
        }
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
        let Ok(actual_root) = git_path_output(
            &path,
            &["rev-parse", "--show-toplevel"],
            Duration::from_secs(30),
        ) else {
            return Ok(StagingCleanupOutcome::OwnershipConflict(
                StagingOwnershipConflict::ExistingOccupantNotProvablyOwned,
            ));
        };
        let Ok(expected_root) = path.canonicalize() else {
            return Ok(StagingCleanupOutcome::OwnershipConflict(
                StagingOwnershipConflict::ExistingOccupantNotProvablyOwned,
            ));
        };
        if actual_root != expected_root {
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
        let status = crate::git_ops::run_git(
            &path,
            &[
                "status",
                "--porcelain=v1",
                "--ignored",
                "--untracked-files=all",
            ],
        )?;
        if !status.is_empty() {
            return Err(
                "owned worktree contains changes or ignored files; manual recovery required"
                    .to_string(),
            );
        }
        crate::git_ops::run_git(
            Path::new(&repo_root),
            &["worktree", "remove", path.to_string_lossy().as_ref()],
        )?;
        Ok(StagingCleanupOutcome::Cleaned)
    })
    .await
}

async fn reconcile_product_creation_reservation(
    manager: &Arc<RuntimeManager>,
    cleanup: &crate::db::ProductCreationCleanupJob,
    reservation: &crate::db::ProductCreationResourceReservation,
) -> Result<bool, String> {
    reconcile_product_creation_reservation_with_hook(manager, cleanup, reservation, async {}).await
}

async fn reconcile_product_creation_reservation_with_hook(
    manager: &Arc<RuntimeManager>,
    cleanup: &crate::db::ProductCreationCleanupJob,
    reservation: &crate::db::ProductCreationResourceReservation,
    after_admission: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<bool, String> {
    let manager = Arc::clone(manager);
    let cleanup = cleanup.clone();
    let reservation = reservation.clone();
    tokio::spawn(async move {
        let _owner = manager.acquire_local_authority_pass().map_err(|()| {
            "product creation cleanup rejected after local authority closure".to_string()
        })?;
        let effect = uuid::Uuid::new_v4().to_string();
        let admission = manager.db().admit_product_creation_cleanup_effect(&cleanup, &reservation, &effect).await;
        let ambiguity = match admission {
            Ok(true) => None,
            Ok(false) => Some("cleanup admission rejected; inspect competing reservations and ownership evidence before manual recovery".to_string()),
            Err(crate::db::DbError::Serialization(error)) => Some(format!("cleanup reference could not be verified: {error}")),
            Err(error) => return Err(error.to_string()),
        };
        if let Some(ambiguity) = ambiguity {
            manager.db().mark_claimed_product_creation_cleanup_ambiguous(
                &cleanup,
                &ambiguity,
                phoenix_time::utc_now(),
            ).await.map_err(|error| error.to_string())?;
            return Ok(false);
        }
        after_admission.await;
        let result: Result<StagingCleanupOutcome, String> = async {
        let admitted = manager.db().admitted_product_creation_cleanup_evidence(&cleanup, &reservation, &effect)
            .await.map_err(|error| error.to_string())?
            .ok_or_else(|| "admitted cleanup evidence unavailable; manual recovery required".to_string())?;
        let source = admitted.source;
        let target_identity = admitted.target;
        let path = Path::new(&reservation.resource_identity);
        let legacy = deterministic_worktree_path(&reservation.repository_identity, cleanup.job.product_conversation_id.as_str());
        let external = external_managed_worktree_path(manager.runtime_home(), Path::new(&reservation.repository_identity), cleanup.job.product_conversation_id.as_str());
        let expected = reservation.id == format!("{}:worktree", cleanup.job.request_id)
            && (path == legacy || external.as_ref().is_ok_and(|candidate| path == candidate));
        if let (Some((root, identity)), Some(target_identity)) = (source.filter(|(root, _)| expected && root == &reservation.repository_identity), target_identity) {
            cleanup_unpublished_product_staging_path_with_source(
                Some(&reservation.resource_identity), Some(&root), reservation.ownership_token.as_deref(),
                Some(identity), Some(target_identity), || {},
            ).await.map_err(|error| error.to_string())?
        } else {
            Err("pinned source identity unavailable or changed; manual recovery required".to_string())
        }
        }.await;
        if matches!(result, Ok(StagingCleanupOutcome::Cleaned)) {
            return manager.db().settle_product_creation_cleanup_effect(&cleanup, &reservation, &effect)
                .await.map_err(|error| error.to_string());
        }
        let reason = format!("creation cleanup requires manual recovery; source identity, repository registration or ownership could not be proven: {result:?}");
        let _ = manager.db().mark_admitted_product_creation_cleanup_ambiguous(
            &cleanup, &reservation, &effect, &reason,
        ).await.map_err(|error| error.to_string())?;
        Ok(false)
    }).await.map_err(|error| error.to_string())?
}

#[cfg(test)]
pub(crate) async fn qualify_reconcile_product_creation_cleanup(
    manager: &Arc<RuntimeManager>,
    cleanup: &crate::db::ProductCreationCleanupJob,
) -> Result<(), String> {
    reconcile_product_creation_cleanup(manager, cleanup).await
}

async fn reconcile_product_creation_cleanup(
    manager: &Arc<RuntimeManager>,
    cleanup: &crate::db::ProductCreationCleanupJob,
) -> Result<(), String> {
    let parent_intent: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM project_parent_first_preparations WHERE request_id = ?1)",
    )
    .bind(&cleanup.job.request_id)
    .fetch_one(manager.db().pool())
    .await
    .map_err(|error| error.to_string())?;
    if parent_intent {
        manager.db().mark_claimed_product_creation_cleanup_ambiguous(
            cleanup,
            "parent-first workspace creation may have an unsettled filesystem effect; manual recovery required",
            phoenix_time::utc_now(),
        ).await.map_err(|error| error.to_string())?;
        return Ok(());
    }
    for reservation in &cleanup.reservations {
        if reservation.status == "released" {
            continue;
        }
        if !reconcile_product_creation_reservation(manager, cleanup, reservation).await? {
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
    match git_path_output(
        cwd,
        &["rev-parse", "--show-toplevel"],
        Duration::from_secs(30),
    ) {
        Ok(root) => {
            let path = root.canonicalize().map_err(|error| {
                format!("could not canonicalize repository checkout root: {error}")
            })?;
            Ok(Some(
                path.to_str()
                    .ok_or("repository checkout root is not valid UTF-8")?
                    .to_string(),
            ))
        }
        Err(error) if error.contains("not a git repository") => Ok(None),
        Err(error) => Err(format!("could not determine repository context: {error}")),
    }
}

fn git_path_output(repo_root: &Path, args: &[&str], timeout: Duration) -> Result<PathBuf, String> {
    use std::os::unix::ffi::OsStringExt;
    let mut output = crate::git_ops::run_git_bytes_bounded(repo_root, args, timeout)?;
    if output.pop() != Some(b'\n') || output.is_empty() || output.contains(&0) {
        return Err("invalid Git path output".to_string());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(output)))
}

#[cfg(unix)]
fn isolated_git_path_output(
    repo_root: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<PathBuf, String> {
    use std::os::unix::ffi::OsStringExt;
    let mut output = crate::git_ops::run_isolated_git_bytes_bounded(repo_root, args, timeout)?;
    if output.pop() != Some(b'\n') || output.is_empty() || output.contains(&0) {
        return Err("invalid Git path output".to_string());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(output)))
}

fn git_common_dir_for_repository_root(repo_root: &Path) -> Result<PathBuf, String> {
    git_path_output(
        repo_root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        Duration::from_secs(30),
    )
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

fn verify_existing_product_creation_staging(
    repo_root: &str,
    path: &Path,
    expected_oid: &str,
    persisted_ownership_token: Option<&str>,
) -> Result<String, String> {
    validate_worktree_belongs_to_repository(repo_root, path).map_err(|error| error.0)?;
    validate_existing_worktree(path).map_err(|error| error.0)?;
    validate_detached_worktree(path, expected_oid)?;
    let expected = persisted_ownership_token
        .ok_or_else(|| "existing staging occupant lacked durable ownership".to_string())?;
    match read_product_creation_owner_marker(path)? {
        Some(actual) if actual == expected => Ok(expected.to_string()),
        _ => Err("existing staging occupant did not match durable ownership".to_string()),
    }
}

fn product_creation_owner_marker_path(worktree_path: &Path) -> Result<PathBuf, String> {
    let git_dir = git_path_output(
        worktree_path,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
        Duration::from_secs(30),
    )?;
    Ok(git_dir.join(PRODUCT_CREATION_OWNER_MARKER))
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

#[cfg(unix)]
fn run_owned_project_checkout(
    child: &std::fs::File,
    source_git_dir: &Path,
    pin: &str,
    before_spawn: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let mut command = crate::git_ops::project_git_command();
    command
        .arg("--git-dir")
        .arg(source_git_dir)
        .args(["worktree", "add", "--detach", "--no-checkout", "."])
        .arg(pin);
    let child_fd = child.as_raw_fd();
    unsafe {
        command.pre_exec(move || {
            if libc::fchdir(child_fd) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    before_spawn()?;
    crate::git_ops::run_project_git_command_bounded(
        command,
        &["worktree", "add"],
        Duration::from_secs(120),
    )?;
    Ok(())
}

#[cfg(unix)]
fn populate_owned_project_checkout(
    child: &std::fs::File,
    git_dir: &Path,
    source_objects: &Path,
    pin: &str,
    authorize: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let objects = source_objects
        .to_str()
        .ok_or("non-UTF-8 object directory is unsupported")?;
    if objects.contains([':', '\n', '\r', '"']) {
        return Err("object directory cannot be safely used as a Git alternate".into());
    }
    let private = git_dir.join("phoenix-populate.git");
    authorize("private-directory")?;
    std::fs::create_dir(&private)
        .map_err(|error| format!("cannot create private Git context: {error}"))?;
    let mut init = crate::git_ops::project_git_command();
    init.args(["init", "--bare", "--template=/dev/null"])
        .arg(&private);
    authorize("private-init")?;
    crate::git_ops::run_project_git_command_bounded(
        init,
        &["init", "--bare"],
        Duration::from_secs(30),
    )?;
    let index = git_dir.join("index");
    if index.exists() || git_dir.join("index.lock").exists() {
        return Err("new Project checkout index already exists".into());
    }
    let mut command = crate::git_ops::project_git_command();
    command
        .args(["-c", "core.bare=false"])
        .arg("--git-dir")
        .arg(&private)
        .args(["--work-tree", ".", "read-tree", "--reset", "-u", pin])
        .env("GIT_INDEX_FILE", index)
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects);
    let child_fd = child.as_raw_fd();
    unsafe {
        command.pre_exec(move || {
            if libc::fchdir(child_fd) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    authorize("populate")?;
    crate::git_ops::run_project_git_command_bounded(
        command,
        &["read-tree"],
        Duration::from_secs(120),
    )?;
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn owned_checkout_substitution_does_not_write_foreign_directory() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let workspace = temp.path().join("workspace");
    let checkout = workspace.join("0-managed");
    let displaced = workspace.join("displaced");
    std::fs::create_dir(&workspace).unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q", "-b", "main"])
        .arg(&source)
        .status()
        .unwrap()
        .success());
    std::fs::write(source.join("tracked"), "owned content").unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["add", "tracked"])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    assert!(phoenix_core::git::test_command(&[])
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "initial"
        ])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    std::fs::create_dir(&checkout).unwrap();
    let child = std::fs::File::open(&checkout).unwrap();
    run_owned_project_checkout(&child, &source.join(".git"), "HEAD", || {
        std::fs::rename(&checkout, &displaced).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        Ok(())
    })
    .unwrap();
    assert!(displaced.join(".git").is_file());
    assert!(!displaced.join("tracked").exists());
    assert_eq!(std::fs::read_dir(&checkout).unwrap().count(), 0);
}

#[cfg(all(test, unix))]
#[test]
#[allow(clippy::too_many_lines)]
fn existing_worker_managed_shared_settlement_replay_and_reopen_git_environment_isolation() {
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    const CHILD: &str = "PHOENIX_ISOLATED_CHECKOUT_CHILD";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = PathBuf::from(root);
        let source = root.join("source");
        let workspace = root.join("workspace");
        let checkout = workspace.join("0-managed");
        let identity = crate::project_root_observation::checkout_identity(&source).unwrap();
        let metadata = std::fs::metadata(&workspace).unwrap();
        let parent = format!("{}:{}", metadata.dev(), metadata.ino());
        let (pin, branch) = strict_isolated_project_pin(&source).unwrap();
        assert_eq!(branch, "main");
        assert_eq!(pin.len(), 40);
        validate_local_project_source(&source, &pin).unwrap();
        std::fs::write(source.join(".git/info/attributes"), "* filter=hostile\n").unwrap();
        assert!(validate_local_project_source(&source, &pin).is_err());
        std::fs::remove_file(source.join(".git/info/attributes")).unwrap();
        use std::os::unix::fs::DirBuilderExt;
        for phase in ["checkout-installation", "registration"] {
            let area = tempfile::tempdir_in(&root).unwrap();
            let destination = area.path().join("checkout");
            let custody = area.path().join("checkout-custody");
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&custody)
                .unwrap();
            let fingerprint = |path: &Path| {
                let metadata = path.metadata().unwrap();
                format!("{}:{}", metadata.dev(), metadata.ino())
            };
            let displaced = area.path().join("displaced");
            let registration_before = std::fs::read_dir(source.join(".git/worktrees"))
                .map(|entries| entries.count())
                .unwrap_or(0);
            let error = create_owned_project_checkout(
                &source,
                &destination,
                &pin,
                "owner",
                &fingerprint(area.path()),
                Some(&(custody.display().to_string(), fingerprint(&custody))),
                &identity,
                |_| {},
                |effect| {
                    if phase == effect {
                        if phase == "registration" {
                            std::fs::rename(&destination, &displaced).unwrap();
                        }
                        std::fs::DirBuilder::new()
                            .mode(0o700)
                            .create(&destination)
                            .unwrap();
                        std::fs::write(destination.join("foreign"), b"foreign").unwrap();
                    }
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(
                error.contains(if phase == "registration" {
                    "owned checkout replaced"
                } else {
                    "cannot exclusively install checkout"
                }),
                "{error}"
            );
            assert_eq!(
                std::fs::read(destination.join("foreign")).unwrap(),
                b"foreign"
            );
            assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 1);
            let unregistered = if phase == "registration" {
                displaced
            } else {
                custody.join("checkout-staging")
            };
            assert_eq!(std::fs::read_dir(unregistered).unwrap().count(), 0);
            assert_eq!(
                std::fs::read_dir(source.join(".git/worktrees"))
                    .map(|entries| entries.count())
                    .unwrap_or(0),
                registration_before
            );
        }
        create_owned_project_checkout(
            &source,
            &checkout,
            &pin,
            "owner",
            &parent,
            None,
            &identity,
            |_| {
                std::fs::write(source.join(".git/info/attributes"), "* filter=hostile\n").unwrap();
                let mut config = std::fs::OpenOptions::new()
                    .append(true)
                    .open(source.join(".git/config"))
                    .unwrap();
                writeln!(
                    config,
                    "[filter \"hostile\"]\n\tsmudge = touch '{}'\n\trequired = true",
                    root.join("filter-ran").display()
                )
                .unwrap();
            },
            |_| Ok(()),
        )
        .unwrap();
        assert!(!root.join("filter-ran").exists());
        assert_eq!(
            std::fs::read_link(checkout.join("link")).unwrap(),
            PathBuf::from("tracked")
        );
        assert_ne!(
            std::fs::metadata(checkout.join("executable"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
        let head = crate::git_ops::run_isolated_git_bytes_bounded(
            &checkout,
            &["rev-parse", "HEAD"],
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(std::str::from_utf8(&head).unwrap().trim(), pin);
        let index = crate::git_ops::run_isolated_git_bytes_bounded(
            &checkout,
            &["ls-files", "--stage"],
            Duration::from_secs(30),
        )
        .unwrap();
        let index = std::str::from_utf8(&index).unwrap();
        assert!(
            index.contains("100755 ") && index.contains("120000 ") && index.contains("\ttracked")
        );
        assert!(phoenix_core::git::observe_linked_worktree_fingerprint(&checkout).is_some());
        assert_eq!(
            std::fs::read_to_string(checkout.join("tracked")).unwrap(),
            "owned content"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("foreign/sentinel")).unwrap(),
            "foreign"
        );
        assert!(!root.join("foreign-index").exists());
        assert!(!root.join("foreign/.git/phoenix-creation.lock").exists());
        assert!(source.join(".git/phoenix-creation.lock").exists());
        assert!(!root.join("hook-ran").exists());
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = root.join("source");
    let foreign = root.join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    std::fs::create_dir(root.join("workspace")).unwrap();
    std::fs::write(foreign.join("sentinel"), "foreign").unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q", "-b", "main"])
        .arg(&foreign)
        .status()
        .unwrap()
        .success());
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q", "-b", "main"])
        .arg(&source)
        .status()
        .unwrap()
        .success());
    std::fs::write(source.join("tracked"), "owned content").unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["add", "tracked"])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    assert!(phoenix_core::git::test_command(&[])
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "initial"
        ])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    std::fs::write(source.join("executable"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(
        source.join("executable"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::os::unix::fs::symlink("tracked", source.join("link")).unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["add", "executable", "link"])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    assert!(phoenix_core::git::test_command(&[])
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "file modes"
        ])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    let hook = source.join(".git/hooks/post-checkout");
    std::fs::write(
        &hook,
        format!("#!/bin/sh\ntouch '{}'\n", root.join("hook-ran").display()),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    for args in [
        vec!["remote", "add", "origin", "invalid://unreachable"],
        vec!["update-ref", "refs/remotes/origin/main", "refs/heads/main"],
        vec![
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    ] {
        assert!(phoenix_core::git::test_command(&[])
            .args(args)
            .current_dir(&source)
            .status()
            .unwrap()
            .success());
    }
    let config = root.join("hostile-config");
    std::fs::write(&config, "[core]\n\tbare = true\n").unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "runtime::creation_worker::existing_worker_managed_shared_settlement_replay_and_reopen_git_environment_isolation",
            "--nocapture",
        ])
        .env(CHILD, &root)
        .env("GIT_DIR", foreign.join(".git"))
        .env("GIT_COMMON_DIR", foreign.join(".git"))
        .env("GIT_WORK_TREE", &foreign)
        .env("GIT_INDEX_FILE", root.join("foreign-index"))
        .env("GIT_CONFIG_GLOBAL", &config)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.bare")
        .env("GIT_CONFIG_VALUE_0", "true")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {} stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "child test did not execute"
    );
}

#[cfg(unix)]
fn bounded_checkout_registration(
    path: &Path,
) -> Result<
    (
        crate::project_root_observation::CheckoutIdentity,
        [PathBuf; 2],
    ),
    String,
> {
    crate::project_root_observation::checkout_registration_with(path, |path, flag| {
        isolated_git_path_output(
            path,
            &["rev-parse", "--path-format=absolute", flag],
            Duration::from_secs(30),
        )
    })
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn create_owned_project_checkout(
    source: &Path,
    destination: &Path,
    pin: &str,
    token: &str,
    expected_parent: &str,
    custody: Option<&(String, String)>,
    expected: &crate::project_root_observation::CheckoutIdentity,
    before_git: impl FnOnce(&Path),
    mut authorize: impl FnMut(&str) -> Result<(), String>,
) -> Result<(String, String, String), String> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let _lock = RepositoryMutationLock::acquire_project(source).map_err(|error| error.0)?;
    let verify_source = || -> Result<PathBuf, String> {
        let metadata = std::fs::metadata(source).map_err(|error| error.to_string())?;
        if !metadata.is_dir()
            || format!("{}:{}", metadata.dev(), metadata.ino()) != expected.checkout
        {
            return Err("Project checkout identity changed".into());
        }
        let (identity, [git_dir, _]) = bounded_checkout_registration(source)?;
        if &identity != expected {
            return Err("Project checkout identity changed".into());
        }
        Ok(git_dir)
    };
    verify_source()?;
    validate_local_project_source(source, pin)?;
    let parent = destination.parent().ok_or("missing checkout parent")?;
    let name = destination.file_name().ok_or("missing checkout name")?;
    if !matches!(
        Path::new(name).components().collect::<Vec<_>>().as_slice(),
        [std::path::Component::Normal(_)]
    ) {
        return Err("invalid checkout name".into());
    }
    let name = std::ffi::CString::new(name.as_bytes()).map_err(|_| "invalid checkout name")?;
    let parent_fd = std::fs::File::open(parent).map_err(|e| e.to_string())?;
    let parent_identity = parent_fd.metadata().map_err(|e| e.to_string())?;
    if format!("{}:{}", parent_identity.dev(), parent_identity.ino()) != expected_parent {
        return Err("workspace parent no longer matches custody".into());
    }
    let verify_parent = || -> Result<(), String> {
        let current = std::fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
        if !current.file_type().is_dir()
            || current.dev() != parent_identity.dev()
            || current.ino() != parent_identity.ino()
        {
            return Err("workspace parent replaced".into());
        }
        Ok(())
    };
    let open_child = |directory: &std::fs::File, name: &std::ffi::CStr| {
        let raw = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            Err(std::io::Error::last_os_error().to_string())
        } else {
            Ok(unsafe { std::fs::File::from_raw_fd(raw) })
        }
    };
    let mkdir_child = |directory: &std::fs::File, name: &std::ffi::CStr| {
        if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            Err(format!(
                "cannot exclusively create checkout: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            open_child(directory, name)
        }
    };
    authorize("checkout-directory")?;
    verify_parent()?;
    let (child, child_identity) = if let Some((custody_path, custody_identity)) = custody {
        let verify_custody = || -> Result<std::fs::Metadata, String> {
            verify_parent()?;
            let current = std::fs::symlink_metadata(custody_path).map_err(|e| e.to_string())?;
            if !current.is_dir()
                || current.mode() & 0o7777 != 0o700
                || current.uid() != unsafe { libc::geteuid() }
                || current.dev() != parent_identity.dev()
                || format!("{}:{}", current.dev(), current.ino()) != *custody_identity
            {
                return Err("checkout staging custody changed".into());
            }
            Ok(current)
        };
        let custody_path = Path::new(custody_path);
        if custody_path.parent() != Some(parent) || custody_path == destination {
            return Err("checkout staging custody is not a distinct sibling".into());
        }
        let custody_name = custody_path.file_name().ok_or("missing custody name")?;
        let custody_name =
            std::ffi::CString::new(custody_name.as_bytes()).map_err(|_| "invalid custody name")?;
        let custody_fd = open_child(&parent_fd, &custody_name)?;
        let opened = custody_fd.metadata().map_err(|e| e.to_string())?;
        let current = verify_custody()?;
        if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
            return Err("checkout staging custody was replaced".into());
        }
        let staged = c"checkout-staging";
        let child = mkdir_child(&custody_fd, staged)?;
        let identity = child.metadata().map_err(|e| e.to_string())?;
        authorize("checkout-installation")?;
        verify_custody()?;
        let staged_identity = open_child(&custody_fd, staged)?
            .metadata()
            .map_err(|e| e.to_string())?;
        if (staged_identity.dev(), staged_identity.ino()) != (identity.dev(), identity.ino()) {
            return Err("staged checkout replaced".into());
        }
        if unsafe {
            super::exclusive_rename::renameat_exclusive(
                custody_fd.as_raw_fd(),
                staged.as_ptr(),
                parent_fd.as_raw_fd(),
                name.as_ptr(),
            )
        } != 0
        {
            return Err(format!(
                "cannot exclusively install checkout: {}",
                std::io::Error::last_os_error()
            ));
        }
        (child, identity)
    } else {
        let child = mkdir_child(&parent_fd, &name)?;
        let identity = child.metadata().map_err(|e| e.to_string())?;
        (child, identity)
    };
    let verify_child = || -> Result<(), String> {
        verify_parent()?;
        let current = std::fs::symlink_metadata(destination).map_err(|e| e.to_string())?;
        if !current.file_type().is_dir()
            || current.dev() != child_identity.dev()
            || current.ino() != child_identity.ino()
        {
            return Err("owned checkout replaced".into());
        }
        Ok(())
    };
    let source_git_dir = verify_source()?;
    verify_child()?;
    run_owned_project_checkout(&child, &source_git_dir, pin, || {
        before_git(parent);
        authorize("registration")?;
        if verify_source()? != source_git_dir {
            return Err("source checkout changed before Git registration".into());
        }
        verify_child()
    })?;
    verify_child()?;
    verify_source()?;
    let (identity, [git_dir, common_dir]) = bounded_checkout_registration(destination)?;
    if identity.common_dir != expected.common_dir
        || git_dir.parent() != Some(common_dir.join("worktrees").as_path())
        || identity.checkout != format!("{}:{}", child_identity.dev(), child_identity.ino())
    {
        return Err("checkout repository or registration changed".into());
    }
    let registration = phoenix_core::git::observe_linked_worktree_fingerprint(destination)
        .ok_or("linked checkout registration missing")?;
    let verify_registration = || -> Result<(), String> {
        verify_child()?;
        verify_source()?;
        let (current, paths) = bounded_checkout_registration(destination)?;
        if current != identity
            || paths[0] != git_dir
            || paths[1] != common_dir
            || phoenix_core::git::observe_linked_worktree_fingerprint(destination).as_ref()
                != Some(&registration)
        {
            return Err("owned checkout registration changed".into());
        }
        verify_child()
    };
    populate_owned_project_checkout(
        &child,
        &git_dir,
        &common_dir.join("objects"),
        pin,
        &mut |phase| {
            authorize(phase)?;
            verify_registration()
        },
    )?;
    authorize("marker")?;
    verify_registration()?;
    let mut marker = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(git_dir.join(PRODUCT_CREATION_OWNER_MARKER))
        .map_err(|e| e.to_string())?;
    marker
        .write_all(token.as_bytes())
        .and_then(|()| marker.sync_all())
        .map_err(|e| e.to_string())?;
    let metadata = std::fs::metadata(destination).map_err(|e| e.to_string())?;
    if identity.checkout != format!("{}:{}", metadata.dev(), metadata.ino()) {
        return Err("checkout identity changed".into());
    }
    verify_child()?;
    Ok((
        identity.checkout,
        format!("{}:{registration}", identity.git_dir),
        identity.common_dir,
    ))
}

#[cfg(unix)]
type BeforeProjectEffect = Box<dyn FnMut(i64, &str) + Send>;

#[cfg(unix)]
struct ProjectStageHooks {
    workspace_parent: Option<PathBuf>,
    before_git: Box<dyn FnOnce(&Path) + Send>,
    before_effect: BeforeProjectEffect,
    after_settle: Box<dyn FnOnce() -> bool + Send>,
}

#[cfg(unix)]
fn project_stage_hooks(request: &str) -> ProjectStageHooks {
    #[cfg(test)]
    {
        let mut guard = PRIVATE_WORKER_QUALIFICATION.lock().unwrap();
        if let Some(config) = guard.as_mut().filter(|config| config.request_id == request) {
            let swap = config.swap_workspace_before_git;
            let pause = config.pause_before_git.take();
            let mut effect_pause = config.pause_effect.take();
            let request_id = request.to_owned();
            return ProjectStageHooks {
                workspace_parent: Some(config.composition_parent.clone()),
                before_git: Box::new(move |parent| {
                    if let Some((started, resume)) = pause {
                        let _ = started.send(());
                        let _ = resume.recv_timeout(Duration::from_secs(120));
                    }
                    if swap {
                        let displaced = parent.with_extension("displaced");
                        std::fs::rename(parent, displaced).unwrap();
                        std::fs::create_dir(parent).unwrap();
                        std::fs::write(parent.join("foreign-sentinel"), "foreign").unwrap();
                    }
                }),
                before_effect: Box::new(move |ordinal, phase| {
                    if effect_pause
                        .as_ref()
                        .is_some_and(|(target_ordinal, target, _, _)| {
                            *target_ordinal == ordinal && *target == phase
                        })
                    {
                        let (_, _, started, resume) = effect_pause.take().unwrap();
                        let _ = started.send(());
                        let _ = resume.recv_timeout(Duration::from_secs(120));
                    }
                }),
                after_settle: Box::new(move || {
                    let signal = PRIVATE_WORKER_QUALIFICATION
                        .lock()
                        .unwrap()
                        .as_mut()
                        .filter(|config| config.request_id == request_id)
                        .and_then(|config| config.interrupt_claim.take());
                    if let Some(signal) = signal {
                        let _ = signal.send(());
                        true
                    } else {
                        false
                    }
                }),
            };
        }
    }
    let _ = request;
    ProjectStageHooks {
        workspace_parent: None,
        before_git: Box::new(|_| {}),
        before_effect: Box::new(|_, _| {}),
        after_settle: Box::new(|| false),
    }
}

#[cfg(all(test, unix))]
pub(crate) async fn stage_private_worker_project(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
) -> Result<(), String> {
    stage_parent_first_project(
        manager,
        claimed,
        project_stage_hooks(&claimed.job.request_id),
    )
    .await
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
async fn stage_parent_first_project(
    manager: &Arc<RuntimeManager>,
    claimed: &crate::db::ClaimedProductCreationJob,
    hooks: ProjectStageHooks,
) -> Result<(), String> {
    use crate::db::ProductCreationProvisioningStage as Stage;
    use phoenix_core::work_scope::{AuthorityKind, EnvironmentContext, RuntimeRole, WorkScopeId};
    let db = manager.db();
    let job = &claimed.job;
    let request = &job.request_id;
    let reservations = db
        .get_product_creation_resource_reservations(request)
        .await
        .map_err(|error| error.to_string())?;
    let plan = db
        .managed_project_plan(request)
        .await
        .map_err(|error| error.to_string())?;
    for root in plan.roots() {
        let phoenix_db::ManagedProjectRoot::Checkout { ordinal, .. } = root else {
            continue;
        };
        let ordinal = *ordinal;
        let reservation_id = format!("{request}:project-root:{ordinal}");
        if reservations
            .iter()
            .any(|reservation| reservation.id == reservation_id && reservation.status == "present")
        {
            continue;
        }
        let persisted_pin = db
            .project_root_start(request, ordinal, &claimed.claim, None)
            .await
            .map_err(|error| error.to_string())?
            .map(|start| start.0);
        let (source, identity) = db
            .claimed_project_git_root(request, ordinal, &claimed.claim)
            .await
            .map_err(|error| error.to_string())?;
        tokio::task::spawn_blocking(move || {
            let source = Path::new(&source);
            crate::project_root_observation::verify_checkout_identity(source, &identity)?;
            let _lock = RepositoryMutationLock::acquire_project(source).map_err(|error| error.0)?;
            crate::project_root_observation::verify_checkout_identity(source, &identity)?;
            let pin = match persisted_pin {
                Some(pin) => pin,
                None => strict_isolated_project_pin(source)?.0,
            };
            validate_local_project_source(source, &pin)
        })
        .await
        .map_err(|error| error.to_string())??;
    }
    let workspace = db
        .prepare_parent_first_project_directory(request, &claimed.claim)
        .await
        .map_err(|e| e.to_string())?;
    if hooks
        .workspace_parent
        .as_deref()
        .is_some_and(|parent| workspace.parent() != Some(parent))
    {
        return Err("workspace authority changed".into());
    }
    let checkout_is_root = db
        .parent_first_checkout_is_root(request)
        .await
        .map_err(|e| e.to_string())?;
    let checkout_destination = |root: &phoenix_db::ManagedProjectRoot| {
        if checkout_is_root {
            workspace.clone()
        } else {
            workspace.join(root.exposure())
        }
    };
    for root in plan.roots() {
        let phoenix_db::ManagedProjectRoot::Checkout { ordinal, .. } = root else {
            continue;
        };
        let reservation_id = format!("{request}:project-root:{ordinal}");
        if reservations
            .iter()
            .any(|reservation| reservation.id == reservation_id && reservation.status == "present")
        {
            continue;
        }
        let destination = checkout_destination(root);
        prepare_project_root_start_at(db, claimed, *ordinal, Some(&destination)).await?;
    }
    let ProjectStageHooks {
        before_git,
        mut before_effect,
        after_settle,
        ..
    } = hooks;
    let mut before_git = Some(before_git);
    let mut after_settle = Some(after_settle);
    for root in plan.roots() {
        let phoenix_db::ManagedProjectRoot::Checkout { ordinal, .. } = root else {
            continue;
        };
        let ordinal = *ordinal;
        let reservation_id = format!("{request}:project-root:{ordinal}");
        if reservations
            .iter()
            .any(|reservation| reservation.id == reservation_id && reservation.status == "present")
        {
            continue;
        }
        let managed_destination = checkout_destination(root);
        let (oid, _, checkout) =
            prepare_project_root_start_at(db, claimed, ordinal, Some(&managed_destination)).await?;
        let (repository, expected) = db
            .claimed_project_git_root(request, ordinal, &claimed.claim)
            .await
            .map_err(|error| error.to_string())?;
        let owner = format!("project:{request}:{ordinal}");
        let effect = format!("project-effect:{request}:{ordinal}");
        let expected_parent = db
            .parent_first_checkout_parent_identity(request, &claimed.claim)
            .await
            .map_err(|e| e.to_string())?;
        let custody = db
            .parent_first_checkout_custody(request)
            .await
            .map_err(|e| e.to_string())?;
        if !db
            .admit_project_creation_effect(request, ordinal, &claimed.claim, &effect)
            .await
            .map_err(|error| error.to_string())?
        {
            return Err("Project checkout effect admission lost".into());
        }
        let source = PathBuf::from(&repository);
        let destination = PathBuf::from(&checkout);
        let pin = oid.clone();
        let token = owner.clone();
        let fence_db = db.clone();
        let fence_request = request.clone();
        let fence_claim = claimed.claim.clone();
        let fence_effect = effect.clone();
        let runtime = tokio::runtime::Handle::current();
        let before_git = before_git.take().unwrap_or_else(|| Box::new(|_| {}));
        let (evidence, returned_hook) = tokio::task::spawn_blocking(move || {
            let evidence = create_owned_project_checkout(
                &source,
                &destination,
                &pin,
                &token,
                &expected_parent,
                custody.as_ref(),
                &expected,
                before_git,
                |phase| {
                    before_effect(ordinal, phase);
                    let live = runtime
                        .block_on(fence_db.project_creation_effect_is_live(
                            &fence_request,
                            ordinal,
                            &fence_claim,
                            &fence_effect,
                        ))
                        .map_err(|error| error.to_string())?;
                    if !live {
                        return Err(format!("Project checkout authority lost before {phase}"));
                    }
                    if let Some(custody) = &custody {
                        if runtime
                            .block_on(fence_db.parent_first_checkout_custody(&fence_request))
                            .map_err(|error| error.to_string())?
                            .as_ref()
                            != Some(custody)
                        {
                            return Err("Project checkout staging custody lost".into());
                        }
                    }
                    Ok(())
                },
            )?;
            Ok::<_, String>((evidence, before_effect))
        })
        .await
        .map_err(|error| error.to_string())??;
        before_effect = returned_hook;
        let physical = phoenix_db::ProjectCreationPhysicalEvidence {
            ownership_token: &owner,
            exact_checkout_oid: &oid,
            checkout_identity: &evidence.0,
            registration_identity: &evidence.1,
            common_identity: &evidence.2,
        };
        if !db
            .settle_project_creation_effect(request, ordinal, &claimed.claim, &effect, &physical)
            .await
            .map_err(|error| error.to_string())?
        {
            return Err("Project checkout settlement lost".into());
        }
        if after_settle.take().is_some_and(|hook| hook()) {
            return Ok(());
        }
    }
    db.prepare_parent_first_shared_link(request, &claimed.claim)
        .await
        .map_err(|e| e.to_string())?;
    let destination = db
        .read_prepared_project_workspace(request, &claimed.claim)
        .await
        .map_err(|e| e.to_string())?;
    let mut current_stage = job.provisioning_stage;
    for stage in [
        Stage::ResolveRepository,
        Stage::ResolveStartingPin,
        Stage::MaterializeWorktree,
        Stage::FinalizeAttachments,
        Stage::CommitMetadata,
    ] {
        checkpoint_product_creation_stage(manager, claimed, &mut current_stage, stage).await?;
    }
    let now = phoenix_time::utc_now();
    let conversation = crate::db::Conversation {
        id: uuid::Uuid::new_v4().to_string(),
        product_conversation_id: job.product_conversation_id.clone(),
        slug: Some(generate_slug()),
        title: Some(title_from_text(&job.intent.objective)),
        cwd: destination.clone(),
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
        conv_mode: ConvMode::Direct,
        runtime_role: RuntimeRole::User,
        attached_work_scope_id: Some(WorkScopeId::new()),
        desired_base_branch: None,
        message_count: 0,
        transcript_generation: 1,
        seed_parent_id: None,
        seed_label: None,
        continued_in_conv_id: None,
        llm_language: job.intent.llm_language,
        spawned_from_conversation_id: None,
    };
    let input = phoenix_db::ProductCreationPublishInput {
        request_id: request.clone(),
        claim: claimed.claim.clone(),
        conversation,
        authority_kind: AuthorityKind::Work,
        environment: EnvironmentContext::UnownedCwd { cwd: destination },
        git_publication: None,
    };
    if !db
        .stage_prepared_project(&input)
        .await
        .map_err(|e| e.to_string())?
    {
        return Err("Project staging claim lost".into());
    }
    manager.kick_creation_worker();
    Ok(())
}

#[allow(dead_code, reason = "Project scheduler is not yet enabled")]
pub(crate) async fn prepare_project_root_start(
    db: &phoenix_db::Database,
    claimed: &phoenix_db::ClaimedProductCreationJob,
    ordinal: i64,
) -> Result<(String, String, String), String> {
    prepare_project_root_start_at(db, claimed, ordinal, None).await
}

async fn prepare_project_root_start_at(
    db: &phoenix_db::Database,
    claimed: &phoenix_db::ClaimedProductCreationJob,
    ordinal: i64,
    destination: Option<&Path>,
) -> Result<(String, String, String), String> {
    let request_id = &claimed.job.request_id;
    if let Some(start) = db
        .project_root_start(request_id, ordinal, &claimed.claim, None)
        .await
        .map_err(|error| error.to_string())?
    {
        if destination.is_some_and(|path| path != Path::new(&start.2)) {
            return Err("existing Project reservation has a different destination".into());
        }
        return Ok(start);
    }
    let (repository, identity) = db
        .claimed_project_git_root(request_id, ordinal, &claimed.claim)
        .await
        .map_err(|error| error.to_string())?;
    let repo_for_pin = repository.clone();
    let (oid, base) = tokio::task::spawn_blocking(move || {
        let path = Path::new(&repo_for_pin);
        if std::fs::canonicalize(path).map_err(|e| e.to_string())? != path {
            return Err(
                "captured Project root no longer resolves to the same location".to_string(),
            );
        }
        phoenix_db::project_root_observation::verify_checkout_identity(path, &identity)?;
        let _lock = RepositoryMutationLock::acquire_project(path).map_err(|e| e.0)?;
        phoenix_db::project_root_observation::verify_checkout_identity(path, &identity)?;
        let pin = strict_isolated_project_pin(path)?;
        validate_local_project_source(path, &pin.0)?;
        phoenix_db::project_root_observation::verify_checkout_identity(path, &identity)?;
        Ok::<_, String>(pin)
    })
    .await
    .map_err(|e| e.to_string())??;
    let key = format!(
        "{}-project-root-{ordinal}",
        claimed.job.product_conversation_id
    );
    #[cfg(all(test, unix))]
    let qualification_home = PRIVATE_WORKER_QUALIFICATION
        .lock()
        .unwrap()
        .as_ref()
        .filter(|config| &config.request_id == request_id)
        .map(|config| config.home.clone());
    let path = if let Some(destination) = destination {
        destination.to_path_buf()
    } else {
        #[cfg(all(test, unix))]
        {
            if let Some(home) = qualification_home {
                external_managed_worktree_path(&home, Path::new(&repository), &key)?
            } else {
                deterministic_worktree_path(&repository, &key)
            }
        }
        #[cfg(not(all(test, unix)))]
        {
            deterministic_worktree_path(&repository, &key)
        }
    };
    let path = path
        .to_str()
        .ok_or("Project reservation path is not UTF-8")?;
    db.project_root_start(
        request_id,
        ordinal,
        &claimed.claim,
        Some((&oid, &base, path)),
    )
    .await
    .map_err(|error| error.to_string())?
    .ok_or_else(|| "Project root reservation was not established".to_string())
}

#[cfg(test)]
fn strict_product_creation_pin(repo_root: &Path) -> Result<(String, String), String> {
    let _lock = RepositoryMutationLock::acquire(repo_root).map_err(|e| e.0)?;
    strict_product_creation_pin_locked(repo_root)
}

fn validate_local_project_config(repo_root: &Path) -> Result<(), String> {
    let format = crate::git_ops::run_isolated_git_bytes_bounded(
        repo_root,
        &["rev-parse", "--show-object-format"],
        Duration::from_secs(30),
    )?;
    if format != b"sha1\n" {
        return Err("only SHA-1 Project repositories are supported".into());
    }
    let config = crate::git_ops::run_isolated_git_bytes_bounded(
        repo_root,
        &["config", "--null", "--list"],
        Duration::from_secs(30),
    )?;
    for entry in config.split(|byte| *byte == 0) {
        let key = entry
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default();
        let key = String::from_utf8_lossy(key).to_ascii_lowercase();
        if key == "extensions.partialclone"
            || (key.starts_with("remote.") && key.ends_with(".promisor"))
        {
            return Err("partial-clone Project sources are unsupported".into());
        }
    }
    Ok(())
}

fn validate_local_project_source(repo_root: &Path, oid: &str) -> Result<(), String> {
    validate_local_project_config(repo_root)?;
    let run = |args: &[&str]| {
        crate::git_ops::run_isolated_git_bytes_bounded(repo_root, args, Duration::from_secs(30))
    };
    let attributes = run(&["rev-parse", "--git-path", "info/attributes"])?;
    let attributes = std::str::from_utf8(&attributes)
        .map_err(|_| "invalid Git attributes path")?
        .trim();
    let attributes = repo_root.join(attributes);
    match std::fs::symlink_metadata(attributes) {
        Ok(_) => return Err("Project sources with info/attributes are unsupported".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not inspect Project attributes: {error}")),
    }
    let paths = run(&["ls-tree", "-r", "--name-only", "-z", oid])?;
    if paths.split(|byte| *byte == 0).any(|path| {
        path.split(|byte| *byte == b'/')
            .any(|component| component == b".gitattributes")
    }) {
        return Err("Project sources with .gitattributes are unsupported".into());
    }
    run(&["archive", "--format=tar", "--output=/dev/null", oid])
        .map_err(|_| "Project commit contents are not completely available locally".to_string())?;
    Ok(())
}

fn strict_isolated_project_pin(repo_root: &Path) -> Result<(String, String), String> {
    validate_local_project_config(repo_root)?;
    let run = |args: &[&str]| -> Result<String, String> {
        let output = crate::git_ops::run_isolated_git_bytes_bounded(
            repo_root,
            args,
            Duration::from_secs(30),
        )?;
        Ok(String::from_utf8_lossy(&output).trim().to_owned())
    };
    let remotes = run(&["remote"])?;
    let (reference, branch) = if remotes.lines().any(|remote| remote.trim() == "origin") {
        let reference = run(&["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])
            .map_err(|_| "origin has no locally recorded default branch".to_string())?;
        let branch = reference
            .strip_prefix("refs/remotes/origin/")
            .filter(|branch| !branch.is_empty())
            .ok_or("origin default is not a local remote-tracking branch")?
            .to_owned();
        (reference, branch)
    } else {
        ("refs/heads/main".to_string(), "main".to_string())
    };
    let oid = run(&["rev-parse", "--verify", &format!("{reference}^{{commit}}")])
        .map_err(|_| "Project starting commit is not available locally".to_string())?;
    Ok((oid, branch))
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

#[allow(clippy::too_many_lines)]
pub(crate) async fn drain_pending_jobs(manager: &Arc<RuntimeManager>) -> Result<(), String> {
    let worker_id = CreationWorkerId(format!("creation-worker-{}", uuid::Uuid::new_v4()));
    let Ok(_product_authority) = manager.acquire_local_authority_pass() else {
        return Ok(());
    };
    while let Some(delivery) = manager
        .db()
        .claim_next_product_creation_delivery_with_managed(
            &worker_id.0,
            &uuid::Uuid::new_v4().to_string(),
            phoenix_time::utc_now(),
            chrono::Duration::seconds(30),
            super::managed_projects_enabled(),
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
        let Some(claimed) = manager
            .db()
            .claim_next_product_creation_with_managed(
                &worker_id.0,
                &uuid::Uuid::new_v4().to_string(),
                phoenix_time::utc_now(),
                chrono::Duration::seconds(30),
                super::managed_projects_enabled(),
            )
            .await
            .map_err(|error| error.to_string())?
        else {
            break;
        };
        if let Err(error) = Box::pin(process_product_creation_until_closed(
            manager,
            claimed.clone(),
        ))
        .await
        {
            cleanup_and_retry_unpublished_product_creation(
                manager,
                &claimed.job.request_id,
                &claimed.claim,
                &claimed.job,
                &error,
            )
            .await?;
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
            let retry_scheduled = manager
                .db()
                .schedule_product_creation_cleanup_retry(
                    &cleanup,
                    phoenix_time::utc_now() + chrono::Duration::seconds(30),
                )
                .await
                .map_err(|db_error| db_error.to_string())?;
            tracing::warn!(request_id = %cleanup.job.request_id, error = %error, retry_scheduled, "product creation cleanup failed; retry is blocked if an effect was admitted");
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
            let _admitted = manager.acquire_local_authority_pass().map_err(|()| {
                "creation cleanup retry rejected after fatal local authority closure".to_string()
            })?;
            let outcome = manager
                .db()
                .schedule_conversation_creation_cleanup_retry(
                    &cleanup,
                    phoenix_time::utc_now() + chrono::Duration::seconds(30),
                )
                .await
                .map_err(|db_error| db_error.to_string())?;
            tracing::warn!(job_id = %cleanup.job_id, error = %error, ?outcome, "conversation creation cleanup failed; retry requires a current claim and no admitted effect");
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
    reconcile_creation_cleanup_with_hook(manager, cleanup, Arc::new(|| Ok(()))).await
}

async fn reconcile_creation_cleanup_with_hook(
    manager: &Arc<RuntimeManager>,
    cleanup: &crate::db::CreationCleanupJob,
    after_admission: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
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
        let after_admission = Arc::clone(&after_admission);
        let cleanup_admission = manager.acquire_local_authority_pass().map_err(|()| {
            "creation cleanup mutation rejected after fatal local authority closure".to_string()
        })?;
        let removed = run_admitted_blocking(cleanup_admission, move || -> Result<bool, String> {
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
            let effect = uuid::Uuid::new_v4().to_string();
            if !runtime
                .block_on(db.admit_legacy_creation_cleanup(
                    &cleanup_for_blocking,
                    &reservation_id,
                    &repo,
                    &resource,
                    &effect,
                ))
                .map_err(|error| error.to_string())?
            {
                return Ok(false);
            }
            after_admission()?;
            remove_owned_worktree_for_cleanup(&repo, Path::new(&resource))?;
            if let Some(branch) = temporary_creation_branch(&cleanup_for_blocking) {
                delete_temporary_creation_branch(&repo, &branch)?;
            }
            runtime
                .block_on(db.settle_legacy_creation_cleanup(
                    &cleanup_for_blocking,
                    &reservation_id,
                    &effect,
                ))
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())??;
        if !removed {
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
}

impl RepositoryMutationLock {
    pub(crate) fn acquire(repo_root: &Path) -> Result<Self, (String, ErrorKind)> {
        Self::acquire_with_timeout(repo_root, Duration::from_secs(30))
    }

    #[cfg(unix)]
    fn acquire_project(repo_root: &Path) -> Result<Self, (String, ErrorKind)> {
        let timeout = Duration::from_secs(30);
        let deadline = phoenix_time::Instant::now() + timeout;
        let common_dir = isolated_git_path_output(
            repo_root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            timeout,
        )
        .map_err(|error| (error, ErrorKind::ServerError))?;
        let (file, lock_path) = Self::open_common_directory_file(&common_dir)?;
        Self::acquire_open_file_until(file, &lock_path, deadline)
    }

    #[cfg(not(unix))]
    fn acquire_project(_repo_root: &Path) -> Result<Self, (String, ErrorKind)> {
        Err((
            "private Project checkout requires Unix".to_string(),
            ErrorKind::ServerError,
        ))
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
                    let guard = Self { file };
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
        let common_dir = git_path_output(
            repo_root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            timeout,
        )
        .map_err(|error| (error, ErrorKind::ServerError))?;
        Self::open_common_directory_file(&common_dir)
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

#[cfg(all(test, unix))]
fn create_non_utf8_fixture_dir(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    match std::fs::create_dir(path) {
        Ok(()) => {
            let actual = path.canonicalize().expect("canonicalize non-UTF-8 fixture");
            assert_eq!(
                actual.file_name().unwrap().as_bytes(),
                path.file_name().unwrap().as_bytes()
            );
            true
        }
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => {
            eprintln!("non-UTF-8 fixture unsupported on this filesystem: {error}");
            false
        }
        Err(error) => panic!("create non-UTF-8 fixture {}: {error}", path.display()),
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
    fn test_runtime_manager(db: Database, home: &Path) -> Arc<RuntimeManager> {
        let environment = phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(home);
        let retriever = Arc::new(db.fts_retriever());
        Arc::new(RuntimeManager::new_with_message_retriever_and_runtime_env(
            db,
            Arc::new(ModelRegistry::new_empty()),
            retriever,
            PlatformCapability::None {
                details: "test".to_string(),
            },
            Arc::new(McpClientManager::new()),
            None,
            &environment,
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
    async fn contended_publication_deferral_yields_queue_and_preserves_reservation() {
        let db = Database::open_in_memory().await.unwrap();
        let first = accept_and_claim_product_at(&db, "contended", Path::new("/tmp")).await;
        let now = phoenix_time::utc_now();
        assert!(db
            .reserve_product_creation_resource(
                "contended:worktree",
                "contended",
                &first.claim,
                "/tmp",
                "/tmp/contended-worktree",
                now,
            )
            .await
            .unwrap());
        db.accept_product_creation("unrelated", &first.job.intent.live_intent().unwrap())
            .await
            .unwrap();
        assert!(db
            .defer_contended_product_creation("contended", &first.claim, now)
            .await
            .unwrap());
        assert!(!db
            .defer_contended_product_creation("contended", &first.claim, now)
            .await
            .unwrap());
        let deferred = product_creation_job(&db, "contended").await;
        assert_eq!(deferred.status, "retry_scheduled");
        assert_eq!(deferred.attempt_count, first.job.attempt_count);
        let next = db
            .claim_next_product_creation("next", "next-token", now, chrono::Duration::seconds(30))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.job.request_id, "unrelated");
        let replay = db
            .claim_product_creation(
                "contended",
                "replay",
                "replay-token",
                deferred.retry_at.unwrap(),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(replay.claim.generation > first.claim.generation);
        let reservations = db
            .get_product_creation_resource_reservations("contended")
            .await
            .unwrap();
        assert_eq!(reservations.len(), 1);
        assert_eq!(reservations[0].resource_identity, "/tmp/contended-worktree");
    }

    #[tokio::test]
    async fn skipped_retry_checkpoint_rejects_replaced_and_cancelled_claims() {
        use phoenix_db::ProductCreationProvisioningStage as Stage;
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
        let directory = tempfile::tempdir().unwrap();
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::too_many_lines)]
    async fn legacy_worker_fences_paused_and_interrupted_cleanup_effects() {
        for interrupted in [false, true] {
            let (_directory, repo) = initialized_product_repository();
            let target = repo.join("partial-checkout");
            std::fs::create_dir(&target).unwrap();
            std::fs::write(target.join("evidence"), b"owned").unwrap();
            let db = Database::open_in_memory().await.unwrap();
            let home = tempfile::tempdir().unwrap();
            let manager = test_runtime_manager(db.clone(), home.path());
            db.create_conversation(
                "legacy-conv",
                "legacy",
                repo.to_str().unwrap(),
                true,
                None,
                None,
            )
            .await
            .unwrap();
            let lease = phoenix_time::utc_now() + chrono::Duration::minutes(5);
            sqlx::query("INSERT INTO conversation_creation_jobs (id, conversation_id, status, stage, generation, intent_json, accepted_at, created_at, updated_at, cleanup_worker_id, cleanup_token, cleanup_lease_until) VALUES ('legacy', 'legacy-conv', 'cancelling', 'validate_intent', 1, '{}', 't', 't', 't', 'worker', 'token', ?1)")
                .bind(lease.to_rfc3339()).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO conversation_creation_resource_reservations (id, job_id, generation, repository_identity, resource_identity, status, created_at, updated_at) VALUES ('legacy-res', 'legacy', 1, ?1, ?2, 'cleanup_required', 't', 't')")
                .bind(repo.to_str().unwrap()).bind(target.to_str().unwrap()).execute(db.pool()).await.unwrap();
            let cleanup = crate::db::CreationCleanupJob {
                job_id: "legacy".into(),
                conversation_id: "legacy-conv".into(),
                intent: phoenix_core::domain::db_schema::ConversationCreationIntent {
                    access_plan: None,
                    cwd: repo.to_string_lossy().into_owned(),
                    model: None,
                    effort: None,
                    text: String::new(),
                    expansion_preflighted: false,
                    llm_text: None,
                    skill_invocation: None,
                    message_id: "message".into(),
                    images: vec![],
                    files: vec![],
                    mode: None,
                    base_branch: None,
                    checkout_ref: None,
                    seed_parent_id: None,
                    seed_label: None,
                    approved_task: None,
                },
                status: "cancelling".into(),
                generation: 1,
                worker_id: "worker".into(),
                token: "token".into(),
                lease_until: lease,
                reservations: vec![crate::db::CreationResourceReservation {
                    id: "legacy-res".into(),
                    job_id: "legacy".into(),
                    generation: 1,
                    repository_identity: repo.to_string_lossy().into_owned(),
                    resource_identity: target.to_string_lossy().into_owned(),
                    status: "cleanup_required".into(),
                }],
            };
            sqlx::query(
                "UPDATE conversation_creation_jobs SET intent_json = ?1 WHERE id = 'legacy'",
            )
            .bind(serde_json::to_string(&cleanup.intent).unwrap())
            .execute(db.pool())
            .await
            .unwrap();
            assert_eq!(
                db.schedule_conversation_creation_cleanup_retry(&cleanup, phoenix_time::utc_now())
                    .await
                    .unwrap(),
                crate::db::CreationCasOutcome::Applied
            );
            sqlx::query("UPDATE conversation_creation_jobs SET cleanup_worker_id = 'worker', cleanup_token = 'token', cleanup_lease_until = ?1 WHERE id = 'legacy'")
                .bind(lease.to_rfc3339()).execute(db.pool()).await.unwrap();
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let entered = std::sync::Mutex::new(Some(entered_tx));
            let release = std::sync::Mutex::new(release_rx);
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let calls_hook = Arc::clone(&calls);
            let hook = Arc::new(move || {
                calls_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                entered.lock().unwrap().take().unwrap().send(()).unwrap();
                release.lock().unwrap().recv().unwrap();
                if interrupted {
                    Err("simulated interrupted effect".into())
                } else {
                    Ok(())
                }
            });
            let worker_manager = Arc::clone(&manager);
            let worker_cleanup = cleanup.clone();
            let worker = tokio::spawn(async move {
                reconcile_creation_cleanup_with_hook(&worker_manager, &worker_cleanup, hook).await
            });
            phoenix_time::timer::timeout(std::time::Duration::from_secs(60), entered_rx)
                .await
                .unwrap()
                .unwrap();
            phoenix_time::timer::timeout(
                std::time::Duration::from_secs(60),
                sqlx::query("INSERT INTO app_settings (key, value) VALUES ('unrelated', 'ok')")
                    .execute(db.pool()),
            )
            .await
            .unwrap()
            .unwrap();
            let conflict = ProductCreationIntent {
                access_plan: None,
                origin: phoenix_db::ProductCreationOrigin::UserApi,
                cwd: target.to_string_lossy().into_owned(),
                objective: "conflict".into(),
                model: None,
                effort: None,
                llm_language: LlmLanguage::Caveman,
                images: Vec::new(),
                workspace: crate::db::ProductCreationWorkspace::default(),
            };
            assert!(db
                .accept_product_creation("conflict", &conflict)
                .await
                .is_err());
            sqlx::query("UPDATE conversation_creation_jobs SET cleanup_lease_until = '2000-01-01T00:00:00Z' WHERE id = 'legacy'").execute(db.pool()).await.unwrap();
            assert!(db
                .claim_next_conversation_creation_cleanup(
                    "other",
                    "other-token",
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(1)
                )
                .await
                .unwrap()
                .is_none());
            assert_eq!(
                db.schedule_conversation_creation_cleanup_retry(&cleanup, phoenix_time::utc_now())
                    .await
                    .unwrap(),
                crate::db::CreationCasOutcome::ClaimLost
            );
            release_tx.send(()).unwrap();
            let result = worker.await.unwrap();
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            let row: (String, Option<String>, Option<String>) = sqlx::query_as("SELECT status, cleanup_effect_token, cleanup_effect_diagnostic FROM conversation_creation_resource_reservations WHERE id = 'legacy-res'").fetch_one(db.pool()).await.unwrap();
            if interrupted {
                assert!(result.is_err());
                assert!(target.join("evidence").exists());
                assert_eq!(row.0, "cleanup_required");
                assert!(row.1.is_some() && row.2.is_some());
                assert!(db
                    .claim_next_conversation_creation_cleanup(
                        "other",
                        "again",
                        phoenix_time::utc_now(),
                        chrono::Duration::minutes(1)
                    )
                    .await
                    .unwrap()
                    .is_none());
            } else {
                assert!(result
                    .unwrap_err()
                    .contains("creation cleanup claim was lost"));
                assert!(!target.exists());
                assert_eq!(row, ("released".to_string(), None, None));
                let reclaimed = db
                    .claim_next_conversation_creation_cleanup(
                        "other",
                        "again",
                        phoenix_time::utc_now(),
                        chrono::Duration::minutes(1),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                reconcile_creation_cleanup(&manager, &reclaimed)
                    .await
                    .unwrap();
                let status: String = sqlx::query_scalar(
                    "SELECT status FROM conversation_creation_jobs WHERE id = 'legacy'",
                )
                .fetch_one(db.pool())
                .await
                .unwrap();
                assert_eq!(status, "cancelled");
                assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_worker_retains_damaged_checkout_evidence() {
        for dangling in [false, true] {
            let (_directory, repo) = initialized_product_repository();
            let target = repo.join("damaged-checkout");
            if dangling {
                std::os::unix::fs::symlink(repo.join("missing"), &target).unwrap();
            } else {
                std::fs::write(&target, b"evidence").unwrap();
            }
            let db = Database::open_in_memory().await.unwrap();
            let home = tempfile::tempdir().unwrap();
            let manager = test_runtime_manager(db.clone(), home.path());
            db.create_conversation(
                "legacy-damaged",
                "legacy-damaged",
                repo.to_str().unwrap(),
                true,
                None,
                None,
            )
            .await
            .unwrap();
            let lease = phoenix_time::utc_now() + chrono::Duration::minutes(5);
            sqlx::query("INSERT INTO conversation_creation_jobs (id, conversation_id, status, stage, generation, intent_json, accepted_at, created_at, updated_at, cleanup_worker_id, cleanup_token, cleanup_lease_until) VALUES ('legacy', 'legacy-damaged', 'cancelling', 'validate_intent', 1, '{}', 't', 't', 't', 'worker', 'token', ?1)")
                .bind(lease.to_rfc3339()).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO conversation_creation_resource_reservations (id, job_id, generation, repository_identity, resource_identity, status, created_at, updated_at) VALUES ('legacy-res', 'legacy', 1, ?1, ?2, 'cleanup_required', 't', 't')")
                .bind(repo.to_str().unwrap()).bind(target.to_str().unwrap()).execute(db.pool()).await.unwrap();
            let intent =
                serde_json::from_value(serde_json::json!({"cwd": repo, "text": "test"})).unwrap();
            let cleanup = crate::db::CreationCleanupJob {
                job_id: "legacy".into(),
                conversation_id: "legacy-damaged".into(),
                intent,
                status: "cancelling".into(),
                generation: 1,
                worker_id: "worker".into(),
                token: "token".into(),
                lease_until: lease,
                reservations: vec![crate::db::CreationResourceReservation {
                    id: "legacy-res".into(),
                    job_id: "legacy".into(),
                    generation: 1,
                    repository_identity: repo.to_string_lossy().into_owned(),
                    resource_identity: target.to_string_lossy().into_owned(),
                    status: "cleanup_required".into(),
                }],
            };
            assert!(reconcile_creation_cleanup(&manager, &cleanup)
                .await
                .is_err());
            let metadata = std::fs::symlink_metadata(&target).unwrap();
            assert_eq!(metadata.file_type().is_symlink(), dangling);
            if !dangling {
                assert_eq!(std::fs::read(&target).unwrap(), b"evidence");
            }
            let status: String = sqlx::query_scalar("SELECT status FROM conversation_creation_resource_reservations WHERE id = 'legacy-res'").fetch_one(db.pool()).await.unwrap();
            assert_eq!(status, "cleanup_required");
        }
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

    #[test]
    fn external_workspace_path_is_separate_and_rejects_symlinks_and_overlap() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let repo = root.path().join("repo");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&repo).unwrap();
        crate::git_ops::run_git(&repo, &["init"]).unwrap();
        let expected = home
            .canonicalize()
            .unwrap()
            .join("Developer/Phoenix/id/checkout");
        assert_eq!(
            external_managed_worktree_path(&home, &repo, "id").unwrap(),
            expected
        );
        assert!(external_managed_worktree_path(&home, &repo, "../escape").is_err());
        assert!(external_managed_worktree_path(&home, &home, "id").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&repo, home.join("Developer")).unwrap();
            assert!(external_managed_worktree_path(&home, &repo, "id").is_err());
        }
    }

    #[test]
    fn external_workspace_rejects_main_checkout_overlap_via_linked_input_and_case_alias() {
        let (_directory, original) = initialized_product_repository();
        let linked_root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let developer = home.path().join("Developer");
        std::fs::create_dir(&developer).unwrap();
        let main = developer.join("phoenix");
        std::fs::rename(&original, &main).unwrap();
        let linked = linked_root.path().join("linked");
        crate::git_ops::run_git(
            &main,
            &[
                "worktree",
                "add",
                "--detach",
                linked.to_str().unwrap(),
                "HEAD",
            ],
        )
        .unwrap();
        if developer.join("Phoenix").exists() {
            assert!(external_managed_worktree_path(home.path(), &main, "id").is_err());
            assert!(external_managed_worktree_path(home.path(), &linked, "id").is_err());
        }
        let home2 = tempfile::tempdir().unwrap();
        let developer2 = home2.path().join("Developer");
        std::fs::create_dir(&developer2).unwrap();
        let main2 = developer2.join("Phoenix");
        std::fs::rename(&main, &main2).unwrap();
        // Relocation invalidates linked .git pointers, so create a new linked input.
        let linked2 = linked_root.path().join("linked2");
        crate::git_ops::run_git(
            &main2,
            &[
                "worktree",
                "add",
                "--detach",
                linked2.to_str().unwrap(),
                "HEAD",
            ],
        )
        .unwrap();
        assert!(external_managed_worktree_path(home2.path(), &linked2, "id").is_err());
    }

    #[test]
    fn external_workspace_rejects_linked_input_whose_main_uses_separate_git_dir() {
        let home = tempfile::tempdir().unwrap();
        let git_storage = tempfile::tempdir().unwrap();
        let linked_root = tempfile::tempdir().unwrap();
        let main = home.path().join("Developer/Phoenix");
        std::fs::create_dir_all(&main).unwrap();
        let git_dir = git_storage.path().join("git-dir");
        for args in [
            vec!["init", "--separate-git-dir", git_dir.to_str().unwrap()],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.invalid"],
            vec![
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        ] {
            crate::git_ops::run_git(&main, &args).unwrap();
        }
        let linked = linked_root.path().join("linked");
        crate::git_ops::run_git(
            &main,
            &[
                "worktree",
                "add",
                "--detach",
                linked.to_str().unwrap(),
                "HEAD",
            ],
        )
        .unwrap();
        let error = external_managed_worktree_path(home.path(), &linked, "id").unwrap_err();
        assert!(
            error.contains("inside an existing Git checkout")
                || error.contains("overlaps an input repository checkout"),
            "{error}"
        );
        assert!(!home.path().join("Developer/Phoenix/id").exists());
    }

    #[test]
    fn external_workspace_rejects_non_utf8_home_before_creating_directories() {
        use std::os::unix::ffi::OsStringExt;
        let (_directory, repo) = initialized_product_repository();
        let root = tempfile::tempdir().unwrap();
        let home = root
            .path()
            .join(std::ffi::OsString::from_vec(b"home-\xff".to_vec()));
        if !create_non_utf8_fixture_dir(&home) {
            return;
        }
        let error = external_managed_worktree_path(&home, &repo, "id").unwrap_err();
        assert!(error.contains("UTF-8"), "{error}");
        assert!(!home.join("Developer").exists());
    }

    #[test]
    fn external_workspace_rejects_unrelated_parent_checkout() {
        let (_directory, repo) = initialized_product_repository();
        let home = tempfile::tempdir().unwrap();
        let developer = home.path().join("Developer");
        std::fs::create_dir(&developer).unwrap();
        crate::git_ops::run_git(&developer, &["init"]).unwrap();
        let error = external_managed_worktree_path(home.path(), &repo, "id").unwrap_err();
        assert!(error.contains("inside an existing Git checkout"), "{error}");
        assert!(!developer.join("Phoenix").exists());
    }

    #[tokio::test]
    async fn creation_uses_exact_repository_with_trailing_space() {
        let (_directory, source) = initialized_product_repository();
        let roots = tempfile::tempdir().unwrap();
        let selected = roots.path().join("repo ");
        let sibling = roots.path().join("repo");
        for path in [&selected, &sibling] {
            crate::git_ops::run_git(
                roots.path(),
                &[
                    "clone",
                    "--no-local",
                    source.to_str().unwrap(),
                    path.to_str().unwrap(),
                ],
            )
            .unwrap();
            crate::git_ops::run_git(path, &["checkout", "-B", "main", "origin/main"]).unwrap();
            crate::git_ops::run_git(path, &["remote", "remove", "origin"]).unwrap();
        }
        crate::git_ops::run_git(
            &selected,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "selected",
            ],
        )
        .unwrap();
        let (expected_oid, _) = strict_product_creation_pin(&selected).unwrap();
        let (sibling_oid, _) = strict_product_creation_pin(&sibling).unwrap();
        assert_ne!(expected_oid, sibling_oid);
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let accepted = crate::conversation_cwd::normalize_product_creation_cwd_intent(
            selected.to_str().unwrap(),
            home.path(),
        )
        .unwrap();
        let accepted_selected = Path::new(&accepted);
        assert_eq!(accepted_selected, selected.canonicalize().unwrap());
        assert_eq!(accepted_selected.file_name().unwrap(), "repo ");
        let claimed = accept_and_claim_product_at(&db, "trailing-space", accepted_selected).await;
        let delivery_result = process_claimed_product_creation(&manager, &claimed).await;
        let job = db
            .get_product_creation_job("trailing-space")
            .await
            .unwrap()
            .unwrap();
        assert!(
            delivery_result.is_ok(),
            "delivery={delivery_result:?}; job={job:?}"
        );
        assert!(job.published_conversation_id.is_some(), "job={job:?}");
        assert_eq!(
            job.pin_exact_checkout_oid.as_deref(),
            Some(expected_oid.as_str())
        );
        let path = external_managed_worktree_path(
            home.path(),
            &selected,
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
        validate_worktree_belongs_to_repository(selected.to_str().unwrap(), &path).unwrap();
        assert!(validate_worktree_belongs_to_repository(sibling.to_str().unwrap(), &path).is_err());
    }

    #[tokio::test]
    async fn external_workspace_accepts_non_utf8_main_with_separate_git_dir() {
        use std::os::unix::ffi::OsStringExt;
        let home = tempfile::tempdir().unwrap();
        let roots = tempfile::tempdir().unwrap();
        let main = roots
            .path()
            .join(std::ffi::OsString::from_vec(b"main-\xff".to_vec()));
        if !create_non_utf8_fixture_dir(&main) {
            return;
        }
        assert_external_workspace_separate_git_dir(home.path(), roots.path(), &main).await;
    }

    #[tokio::test]
    async fn external_workspace_accepts_utf8_main_with_separate_git_dir() {
        let home = tempfile::tempdir().unwrap();
        let roots = tempfile::tempdir().unwrap();
        let main = roots.path().join("main");
        std::fs::create_dir(&main).unwrap();
        assert_external_workspace_separate_git_dir(home.path(), roots.path(), &main).await;
    }

    async fn assert_external_workspace_separate_git_dir(home: &Path, roots: &Path, main: &Path) {
        for args in [
            vec![
                "init",
                "--initial-branch=main",
                "--separate-git-dir",
                "git-dir",
            ],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.invalid"],
            vec![
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        ] {
            crate::git_ops::run_git(main, &args).unwrap();
        }
        let linked = roots.join("linked");
        crate::git_ops::run_git(
            main,
            &[
                "worktree",
                "add",
                "--detach",
                linked.to_str().unwrap(),
                "HEAD",
            ],
        )
        .unwrap();
        assert!(external_managed_worktree_path(home, &linked, "id").is_ok());
        let db = Database::open_in_memory().await.unwrap();
        let manager = test_runtime_manager(db.clone(), home);
        let accepted_linked = linked.canonicalize().unwrap();
        let claimed =
            accept_and_claim_product_at(&db, "separate-git-dir-main", &accepted_linked).await;
        let delivery_result = process_claimed_product_creation(&manager, &claimed).await;
        let job = db
            .get_product_creation_job("separate-git-dir-main")
            .await
            .unwrap()
            .unwrap();
        assert!(
            delivery_result.is_ok(),
            "delivery={delivery_result:?}; job={job:?}"
        );
        assert!(job.published_conversation_id.is_some(), "job={job:?}");
    }

    #[tokio::test]
    async fn lost_git_repository_cannot_publish_direct_over_active_reservation() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "lost-git", &repo).await;
        let path = external_managed_worktree_path(
            manager.runtime_home(),
            &repo,
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "lost-git:worktree",
                "lost-git",
                &claimed.claim,
                repo.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        std::fs::rename(repo.join(".git"), repo.join("git-hidden")).unwrap();
        let error = process_claimed_product_creation(&manager, &claimed)
            .await
            .unwrap_err();
        assert!(error.contains("active worktree reservation"), "{error}");
        cleanup_and_retry_unpublished_product_creation(
            &manager,
            "lost-git",
            &claimed.claim,
            &claimed.job,
            &error,
        )
        .await
        .unwrap();
        let job = db
            .get_product_creation_job("lost-git")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "cleanup_ambiguous");
        assert!(job.published_conversation_id.is_none());
        assert_ne!(
            db.get_product_creation_resource_reservations("lost-git")
                .await
                .unwrap()[0]
                .status,
            "released"
        );
    }

    #[tokio::test]
    async fn replay_rejects_same_oid_checkout_from_replaced_repository() {
        let (_directory, repo) = initialized_product_repository();
        let linked_root = tempfile::tempdir().unwrap();
        let linked = linked_root.path().join("linked-input");
        crate::git_ops::run_git(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                linked.to_str().unwrap(),
                "HEAD",
            ],
        )
        .unwrap();
        let linked = linked.canonicalize().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "replaced-input", &linked).await;
        let (oid, base) = strict_product_creation_pin(&linked).unwrap();
        assert!(db
            .pin_product_creation_with_source(
                "replaced-input",
                &claimed.claim,
                &oid,
                &base,
                linked.to_str().unwrap(),
                &phoenix_db::project_root_observation::checkout_identity(&linked).unwrap()
            )
            .await
            .unwrap());
        let path = external_managed_worktree_path(
            manager.runtime_home(),
            &linked,
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            &repo,
            &["worktree", "add", "--detach", path.to_str().unwrap(), &oid],
        )
        .unwrap();
        write_product_creation_owner_marker(&path, "owner").unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "replaced-input:worktree",
                "replaced-input",
                &claimed.claim,
                linked.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "replaced-input",
                &claimed.claim,
                path.to_str().unwrap(),
                "owner",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        std::fs::rename(&linked, linked_root.path().join("old-linked")).unwrap();
        crate::git_ops::run_git(
            linked_root.path(),
            &[
                "clone",
                "--no-local",
                repo.to_str().unwrap(),
                linked.to_str().unwrap(),
            ],
        )
        .unwrap();
        let refreshed = db
            .get_product_creation_job("replaced-input")
            .await
            .unwrap()
            .unwrap();
        let replay = crate::db::ClaimedProductCreationJob {
            job: refreshed,
            claim: claimed.claim.clone(),
        };
        let error = process_claimed_product_creation(&manager, &replay)
            .await
            .unwrap_err();
        assert!(
            error.contains("source identity requires manual recovery"),
            "{error}"
        );
        assert!(path.exists());
        assert!(db
            .get_product_creation_job("replaced-input")
            .await
            .unwrap()
            .unwrap()
            .published_conversation_id
            .is_none());
    }

    #[tokio::test]
    async fn cleanup_fences_stale_claim_and_missing_source_without_releasing_owned_worktree() {
        assert_cleanup_fences_unproven_ownership(false).await;
    }

    #[tokio::test]
    async fn cleanup_fences_mismatched_reservation_without_releasing_owned_worktree() {
        assert_cleanup_fences_unproven_ownership(true).await;
    }

    #[allow(clippy::too_many_lines)]
    async fn assert_cleanup_fences_unproven_ownership(mismatch: bool) {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "cleanup-source", &repo).await;
        let path = deterministic_worktree_path(
            repo.to_str().unwrap(),
            claimed.job.product_conversation_id.as_str(),
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                path.to_str().unwrap(),
                "HEAD",
            ],
        )
        .unwrap();
        write_product_creation_owner_marker(&path, "owner").unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "cleanup-source:worktree",
                "cleanup-source",
                &claimed.claim,
                repo.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "cleanup-source",
                &claimed.claim,
                path.to_str().unwrap(),
                "owner",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_worktree_identity(
                "cleanup-source:worktree",
                &claimed.claim,
                &phoenix_db::project_root_observation::checkout_identity(&path).unwrap(),
            )
            .await
            .unwrap());
        sqlx::query("UPDATE product_creation_jobs SET pin_exact_checkout_oid = 'abc123', pin_logical_base = 'main', pin_freshness = 'fresh' WHERE request_id = 'cleanup-source'")
            .execute(db.pool()).await.unwrap();
        assert!(db
            .cancel_product_creation("cleanup-source", phoenix_time::utc_now())
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleaner",
                "cleanup-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let mut stale = cleanup.clone();
        stale.claim.token = "stale-token".into();
        assert!(
            !reconcile_product_creation_reservation(&manager, &stale, &stale.reservations[0])
                .await
                .unwrap()
        );
        let mut reservation = cleanup.reservations[0].clone();
        if mismatch {
            reservation.ownership_token = Some("different-owner".into());
        }
        assert!(
            !reconcile_product_creation_reservation(&manager, &cleanup, &reservation)
                .await
                .unwrap()
        );
        assert!(path.exists());
        let reservations = db
            .get_product_creation_resource_reservations("cleanup-source")
            .await
            .unwrap();
        assert_eq!(reservations[0].status, "cleanup_required");
        assert_eq!(reservations[0].ownership_token.as_deref(), Some("owner"));
        let job = db
            .get_product_creation_job("cleanup-source")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "cleanup_ambiguous");
        let error = job.last_error.unwrap();
        let expected = if mismatch {
            "admission rejected"
        } else {
            "source identity"
        };
        assert!(error.contains(expected), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn cleanup_refuses_checkout_already_accepted_as_shared_input() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "referenced-cleanup", &repo).await;
        let path = deterministic_worktree_path(
            repo.to_str().unwrap(),
            claimed.job.product_conversation_id.as_str(),
        );
        let (oid, base) = strict_product_creation_pin(&repo).unwrap();
        let source = phoenix_db::project_root_observation::checkout_identity(&repo).unwrap();
        assert!(db
            .pin_product_creation_with_source(
                "referenced-cleanup",
                &claimed.claim,
                &oid,
                &base,
                repo.to_str().unwrap(),
                &source
            )
            .await
            .unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            &repo,
            &["worktree", "add", "--detach", path.to_str().unwrap(), &oid],
        )
        .unwrap();
        write_product_creation_owner_marker(&path, "owner").unwrap();
        let shared_outcome = db
            .accept_product_creation(
                "shared-reference",
                &ProductCreationIntent {
                    access_plan: None,
                    origin: phoenix_db::ProductCreationOrigin::UserApi,
                    cwd: path.to_string_lossy().into_owned(),
                    objective: "inspect".to_string(),
                    model: None,
                    effort: None,
                    llm_language: LlmLanguage::Caveman,
                    images: Vec::new(),
                    workspace: crate::db::ProductCreationWorkspace::UseThisCheckout,
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            shared_outcome,
            crate::db::ProductCreationAcceptOutcome::Accepted(_)
        ));
        assert!(db
            .reserve_product_creation_resource(
                "referenced-cleanup:worktree",
                "referenced-cleanup",
                &claimed.claim,
                repo.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "referenced-cleanup",
                &claimed.claim,
                path.to_str().unwrap(),
                "owner",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        let original = phoenix_db::project_root_observation::checkout_identity(&path).unwrap();
        assert!(db
            .record_product_creation_worktree_identity(
                "referenced-cleanup:worktree",
                &claimed.claim,
                &original
            )
            .await
            .unwrap());
        assert!(db
            .cancel_product_creation("referenced-cleanup", phoenix_time::utc_now())
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleaner",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(!reconcile_product_creation_reservation(
            &manager,
            &cleanup,
            &cleanup.reservations[0]
        )
        .await
        .unwrap());
        assert!(path.is_dir());
        let job = db
            .get_product_creation_job("referenced-cleanup")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "cleanup_ambiguous");
        let cleanup_effect_admissions: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM product_creation_project_effect_admissions WHERE request_id = ?1",
        )
        .bind("referenced-cleanup")
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            cleanup_effect_admissions, 0,
            "cleanup must not admit an effect against a shared input"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn cleanup_uses_admitted_identity_before_removing_replacement() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "snapshot-cleanup", &repo).await;
        let path = deterministic_worktree_path(
            repo.to_str().unwrap(),
            claimed.job.product_conversation_id.as_str(),
        );
        let (oid, base) = strict_product_creation_pin(&repo).unwrap();
        let source = phoenix_db::project_root_observation::checkout_identity(&repo).unwrap();
        assert!(db
            .pin_product_creation_with_source(
                "snapshot-cleanup",
                &claimed.claim,
                &oid,
                &base,
                repo.to_str().unwrap(),
                &source
            )
            .await
            .unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            &repo,
            &["worktree", "add", "--detach", path.to_str().unwrap(), &oid],
        )
        .unwrap();
        write_product_creation_owner_marker(&path, "owner").unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "snapshot-cleanup:worktree",
                "snapshot-cleanup",
                &claimed.claim,
                repo.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "snapshot-cleanup",
                &claimed.claim,
                path.to_str().unwrap(),
                "owner",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        let original = phoenix_db::project_root_observation::checkout_identity(&path).unwrap();
        assert!(db
            .record_product_creation_worktree_identity(
                "snapshot-cleanup:worktree",
                &claimed.claim,
                &original
            )
            .await
            .unwrap());
        assert!(db
            .cancel_product_creation("snapshot-cleanup", phoenix_time::utc_now())
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleaner",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let reservation = cleanup.reservations[0].clone();
        let (admitted_tx, admitted_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn({
            let manager = Arc::clone(&manager);
            let cleanup = cleanup.clone();
            let reservation = reservation.clone();
            async move {
                reconcile_product_creation_reservation_with_hook(
                    &manager,
                    &cleanup,
                    &reservation,
                    async move {
                        admitted_tx.send(()).unwrap();
                        resume_rx.await.unwrap();
                    },
                )
                .await
            }
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), admitted_rx)
            .await
            .unwrap()
            .unwrap();
        let snapshot: (String, String, String) = sqlx::query_as("SELECT target_checkout, target_git_dir, target_common_dir FROM product_creation_cleanup_evidence WHERE reservation_id = ?1")
            .bind(&reservation.id).fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            snapshot,
            (
                original.checkout.clone(),
                original.git_dir.clone(),
                original.common_dir.clone()
            )
        );
        let moved = path.with_extension("original");
        crate::git_ops::run_git(
            &repo,
            &[
                "worktree",
                "move",
                path.to_str().unwrap(),
                moved.to_str().unwrap(),
            ],
        )
        .unwrap();
        crate::git_ops::run_git(
            &repo,
            &["worktree", "add", "--detach", path.to_str().unwrap(), &oid],
        )
        .unwrap();
        write_product_creation_owner_marker(&path, "owner").unwrap();
        let replacement = phoenix_db::project_root_observation::checkout_identity(&path).unwrap();
        assert_ne!(replacement.checkout, original.checkout);
        validate_worktree_belongs_to_repository(repo.to_str().unwrap(), &path).unwrap();
        assert!(crate::git_ops::run_git(
            &path,
            &[
                "status",
                "--porcelain=v1",
                "--ignored",
                "--untracked-files=all"
            ]
        )
        .unwrap()
        .is_empty());
        let changed = sqlx::query("INSERT OR REPLACE INTO product_creation_worktree_identities (reservation_id, checkout_identity, git_dir_identity, common_dir_identity) VALUES (?1, ?2, ?3, ?4)")
            .bind(&reservation.id).bind(&replacement.checkout).bind(&replacement.git_dir).bind(&replacement.common_dir).execute(db.pool()).await.unwrap();
        assert_eq!(changed.rows_affected(), 1);
        let live: (String, String, String) = sqlx::query_as("SELECT checkout_identity, git_dir_identity, common_dir_identity FROM product_creation_worktree_identities WHERE reservation_id = ?1")
            .bind(&reservation.id).fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            live,
            (
                replacement.checkout.clone(),
                replacement.git_dir.clone(),
                replacement.common_dir.clone()
            )
        );
        resume_tx.send(()).unwrap();
        assert!(
            !phoenix_time::timer::timeout(std::time::Duration::from_secs(30), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        );
        assert!(path.exists());
        assert!(moved.exists());
        assert_eq!(
            phoenix_db::project_root_observation::checkout_identity(&path)
                .unwrap()
                .checkout,
            replacement.checkout
        );
        let job = db
            .get_product_creation_job("snapshot-cleanup")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "cleanup_ambiguous");
        assert!(job
            .last_error
            .unwrap()
            .contains("worktree identity requires manual recovery"));
        assert_eq!(
            read_product_creation_owner_marker(&path)
                .unwrap()
                .as_deref(),
            Some("owner")
        );
        assert_eq!(
            db.get_product_creation_resource_reservations("snapshot-cleanup")
                .await
                .unwrap()[0]
                .status,
            "cleanup_required"
        );
        let retained: (String, String, String) = sqlx::query_as("SELECT target_checkout, target_git_dir, target_common_dir FROM product_creation_cleanup_evidence WHERE reservation_id = ?1")
            .bind(&reservation.id).fetch_one(db.pool()).await.unwrap();
        assert_eq!(retained, snapshot);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn owned_creation_cleanup_completes_cancellation_and_deletion() {
        for scenario in 0..10 {
            let deletion = scenario == 1 || scenario == 3;
            let (_directory, repo) = initialized_product_repository();
            let db = Database::open_in_memory().await.unwrap();
            let home = tempfile::tempdir().unwrap();
            let manager = test_runtime_manager(db.clone(), home.path());
            let claimed = accept_and_claim_product_at(&db, "owned-cleanup", &repo).await;
            let path = deterministic_worktree_path(
                repo.to_str().unwrap(),
                claimed.job.product_conversation_id.as_str(),
            );
            let (oid, base) = strict_product_creation_pin(&repo).unwrap();
            let identity = phoenix_db::project_root_observation::checkout_identity(&repo).unwrap();
            assert!(db
                .pin_product_creation_with_source(
                    "owned-cleanup",
                    &claimed.claim,
                    &oid,
                    &base,
                    repo.to_str().unwrap(),
                    &identity
                )
                .await
                .unwrap());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            crate::git_ops::run_git(
                &repo,
                &["worktree", "add", "--detach", path.to_str().unwrap(), &oid],
            )
            .unwrap();
            write_product_creation_owner_marker(&path, "owner").unwrap();
            assert!(db
                .reserve_product_creation_resource(
                    "owned-cleanup:worktree",
                    "owned-cleanup",
                    &claimed.claim,
                    repo.to_str().unwrap(),
                    path.to_str().unwrap(),
                    phoenix_time::utc_now()
                )
                .await
                .unwrap());
            assert!(db
                .record_product_creation_resource_ownership(
                    "owned-cleanup",
                    &claimed.claim,
                    path.to_str().unwrap(),
                    "owner",
                    phoenix_time::utc_now()
                )
                .await
                .unwrap());
            let target_identity =
                phoenix_db::project_root_observation::checkout_identity(&path).unwrap();
            assert!(db
                .record_product_creation_worktree_identity(
                    "owned-cleanup:worktree",
                    &claimed.claim,
                    &target_identity
                )
                .await
                .unwrap());
            if deletion {
                assert!(db
                    .request_product_creation_deletion("owned-cleanup", phoenix_time::utc_now())
                    .await
                    .unwrap());
            } else {
                assert!(db
                    .cancel_product_creation("owned-cleanup", phoenix_time::utc_now())
                    .await
                    .unwrap());
            }
            if scenario == 2 || scenario == 3 {
                std::fs::rename(&path, path.with_extension("original")).unwrap();
                std::fs::create_dir(&path).unwrap();
                std::fs::copy(
                    path.with_extension("original").join(".git"),
                    path.join(".git"),
                )
                .unwrap();
                std::fs::write(path.join("foreign-data"), "do not delete").unwrap();
            }
            if scenario == 6 {
                let other = accept_and_claim_product_at(&db, "competing-cleanup", &repo).await;
                assert!(db
                    .reserve_product_creation_resource(
                        "competing-cleanup:worktree",
                        "competing-cleanup",
                        &other.claim,
                        repo.to_str().unwrap(),
                        path.to_str().unwrap(),
                        phoenix_time::utc_now(),
                    )
                    .await
                    .unwrap());
                std::fs::write(path.join("foreign-data"), "do not delete").unwrap();
            }
            if scenario == 5 {
                std::fs::write(repo.join(".git/info/exclude"), "foreign-data\n").unwrap();
                std::fs::write(path.join("foreign-data"), "do not delete").unwrap();
            }
            if scenario == 4 {
                std::fs::rename(&repo, repo.with_extension("original")).unwrap();
                std::fs::create_dir(&repo).unwrap();
                std::fs::write(repo.join("foreign-data"), "do not delete").unwrap();
            }
            let damaged_reference = if scenario == 9 {
                path.join("damaged-reference")
            } else {
                home.path().join("damaged-reference")
            };
            if scenario >= 7 {
                std::fs::create_dir(&damaged_reference).unwrap();
                db.create_conversation(
                    "damaged-reference",
                    "damaged",
                    damaged_reference.to_str().unwrap(),
                    true,
                    None,
                    Some("gpt-5"),
                )
                .await
                .unwrap();
                std::fs::remove_dir(&damaged_reference).unwrap();
                if scenario == 7 || scenario == 9 {
                    std::fs::write(&damaged_reference, "preserve reference").unwrap();
                } else {
                    std::os::unix::fs::symlink(
                        home.path().join("missing-reference"),
                        &damaged_reference,
                    )
                    .unwrap();
                }
            }
            let cleanup = db
                .claim_next_product_creation_cleanup(
                    "cleaner",
                    "token",
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            reconcile_product_creation_cleanup(&manager, &cleanup)
                .await
                .unwrap();
            if scenario == 9 {
                assert_eq!(
                    std::fs::read_to_string(&damaged_reference).unwrap(),
                    "preserve reference"
                );
                assert_eq!(
                    db.get_product_creation_job("owned-cleanup")
                        .await
                        .unwrap()
                        .unwrap()
                        .status,
                    "cleanup_ambiguous"
                );
                let admitted: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id = 'owned-cleanup'")
                    .fetch_one(db.pool()).await.unwrap();
                assert_eq!(admitted, 0);
                assert!(path.exists());
                continue;
            }
            if (2..7).contains(&scenario) {
                let foreign = if scenario == 4 { &repo } else { &path };
                assert_eq!(
                    std::fs::read_to_string(foreign.join("foreign-data")).unwrap(),
                    "do not delete"
                );
                if scenario == 4 {
                    let relocated = repo
                        .with_extension("original")
                        .join(path.strip_prefix(&repo).unwrap());
                    assert!(relocated.exists());
                }
                let job = db
                    .get_product_creation_job("owned-cleanup")
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(job.status, "cleanup_ambiguous");
                assert_ne!(
                    db.get_product_creation_resource_reservations("owned-cleanup")
                        .await
                        .unwrap()[0]
                        .status,
                    "released"
                );
                let admitted: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id = ?1")
                    .bind("owned-cleanup")
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
                assert_eq!(admitted, i64::from(scenario != 6));
                assert!(job
                    .last_error
                    .as_deref()
                    .is_some_and(|reason| reason.contains("manual recovery")));
                assert!(db
                    .claim_next_product_creation_cleanup(
                        "other",
                        "other-token",
                        phoenix_time::utc_now() + chrono::Duration::minutes(10),
                        chrono::Duration::minutes(1),
                    )
                    .await
                    .unwrap()
                    .is_none());
                continue;
            }
            if scenario == 7 {
                assert_eq!(
                    std::fs::read_to_string(&damaged_reference).unwrap(),
                    "preserve reference"
                );
            } else if scenario == 8 {
                assert_eq!(
                    std::fs::read_link(&damaged_reference).unwrap(),
                    home.path().join("missing-reference")
                );
            }
            assert!(!path.exists());
            assert!(db
                .get_product_creation_resource_reservations("owned-cleanup")
                .await
                .unwrap()
                .iter()
                .all(|r| r.status == "released"));
            let job = db.get_product_creation_job("owned-cleanup").await.unwrap();
            if deletion {
                assert!(job.is_none());
            } else {
                assert_eq!(job.unwrap().status, "cancelled");
            }
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn admitted_creation_cleanup_blocks_reclaim_and_settles_after_expiry() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let claimed = accept_and_claim_product_at(&db, "cleanup-admission", &repo).await;
        assert!(db
            .reserve_product_creation_resource(
                "cleanup-admission:worktree",
                "cleanup-admission",
                &claimed.claim,
                repo.to_str().unwrap(),
                "/tmp/admitted-cleanup",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "cleanup-admission",
                &claimed.claim,
                "/tmp/admitted-cleanup",
                "owner",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(db
            .cancel_product_creation("cleanup-admission", phoenix_time::utc_now())
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleaner",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let reservation = &cleanup.reservations[0];
        sqlx::query("INSERT INTO product_creation_source_identities (request_id, source_root, checkout_identity, git_dir_identity, common_dir_identity) VALUES (?1, 'original', 'original', 'original', 'original')")
            .bind(&cleanup.job.request_id).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_worktree_identities (reservation_id, checkout_identity, git_dir_identity, common_dir_identity) VALUES (?1, 'original', 'original', 'original')")
            .bind(&reservation.id).execute(db.pool()).await.unwrap();
        assert!(db
            .admit_product_creation_cleanup_effect(&cleanup, reservation, "effect")
            .await
            .unwrap());
        assert!(!db
            .admit_product_creation_cleanup_effect(&cleanup, reservation, "duplicate")
            .await
            .unwrap());
        assert!(!db
            .request_product_creation_deletion("cleanup-admission", phoenix_time::utc_now())
            .await
            .unwrap());
        let retained = db
            .get_product_creation_job("cleanup-admission")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.status, cleanup.job.status);
        assert_eq!(retained.claim_generation, cleanup.claim.generation);
        let reservations = db
            .get_product_creation_resource_reservations("cleanup-admission")
            .await
            .unwrap();
        assert_eq!(reservations[0].generation, reservation.generation);
        assert_eq!(reservations[0].status, reservation.status);
        assert_eq!(reservations[0].ownership_token, reservation.ownership_token);
        assert!(db
            .admitted_product_creation_cleanup_evidence(&cleanup, reservation, "effect")
            .await
            .unwrap()
            .is_some());
        assert!(!db
            .schedule_product_creation_cleanup_retry(&cleanup, phoenix_time::utc_now())
            .await
            .unwrap());
        sqlx::query("UPDATE product_creation_jobs SET cleanup_lease_until_unix_micros = 1 WHERE request_id = 'cleanup-admission'").execute(db.pool()).await.unwrap();
        let future = phoenix_time::utc_now() + chrono::Duration::minutes(10);
        assert!(db
            .claim_next_product_creation_cleanup(
                "other",
                "other-token",
                future,
                chrono::Duration::minutes(1)
            )
            .await
            .unwrap()
            .is_none());
        sqlx::query("UPDATE product_creation_resource_reservations SET ownership_token = 'replacement' WHERE id = ?1")
            .bind(&reservation.id).execute(db.pool()).await.unwrap();
        let mut altered = reservation.clone();
        altered.ownership_token = Some("replacement".to_string());
        assert!(!db
            .settle_product_creation_cleanup_effect(&cleanup, &altered, "effect")
            .await
            .unwrap());
        sqlx::query("UPDATE product_creation_resource_reservations SET ownership_token = 'owner' WHERE id = ?1")
            .bind(&reservation.id).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT OR REPLACE INTO product_creation_source_identities (request_id, source_root, checkout_identity, git_dir_identity, common_dir_identity) VALUES (?1, 'original', 'new', 'original', 'original')")
            .bind(&cleanup.job.request_id).execute(db.pool()).await.unwrap();
        let admitted = db
            .admitted_product_creation_cleanup_evidence(&cleanup, reservation, "effect")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(admitted.source.unwrap().1.checkout, "original");
        assert_eq!(admitted.target.unwrap().checkout, "original");
        assert!(!db
            .settle_product_creation_cleanup_effect(&cleanup, reservation, "effect")
            .await
            .unwrap());
        sqlx::query("INSERT OR REPLACE INTO product_creation_source_identities (request_id, source_root, checkout_identity, git_dir_identity, common_dir_identity) VALUES (?1, 'original', 'original', 'original', 'original')")
            .bind(&cleanup.job.request_id).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT OR REPLACE INTO product_creation_worktree_identities (reservation_id, checkout_identity, git_dir_identity, common_dir_identity) VALUES (?1, 'new', 'original', 'original')")
            .bind(&reservation.id).execute(db.pool()).await.unwrap();
        let admitted = db
            .admitted_product_creation_cleanup_evidence(&cleanup, reservation, "effect")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(admitted.target.unwrap().checkout, "original");
        assert!(!db
            .settle_product_creation_cleanup_effect(&cleanup, reservation, "effect")
            .await
            .unwrap());
        sqlx::query("INSERT OR REPLACE INTO product_creation_worktree_identities (reservation_id, checkout_identity, git_dir_identity, common_dir_identity) VALUES (?1, 'original', 'original', 'original')")
            .bind(&reservation.id).execute(db.pool()).await.unwrap();
        assert!(!db
            .settle_product_creation_cleanup_effect(&cleanup, reservation, "wrong-effect")
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_resource_reservations("cleanup-admission")
                .await
                .unwrap()[0]
                .status,
            "cleanup_required"
        );
        assert!(db
            .settle_product_creation_cleanup_effect(&cleanup, reservation, "effect")
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_resource_reservations("cleanup-admission")
                .await
                .unwrap()[0]
                .status,
            "released"
        );
    }

    #[tokio::test]
    async fn cleanup_settlement_matches_null_owner_without_proving_custody() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let claimed = accept_and_claim_product_at(&db, "null-owner", &repo).await;
        assert!(db
            .reserve_product_creation_resource(
                "null-owner:worktree",
                "null-owner",
                &claimed.claim,
                repo.to_str().unwrap(),
                "/tmp/null-owner",
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        assert!(db
            .cancel_product_creation("null-owner", phoenix_time::utc_now())
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let reservation = &cleanup.reservations[0];
        assert!(reservation.ownership_token.is_none());
        assert!(db
            .admit_product_creation_cleanup_effect(&cleanup, reservation, "effect")
            .await
            .unwrap());
        assert!(db
            .settle_product_creation_cleanup_effect(&cleanup, reservation, "effect")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn failed_creation_retains_missing_reserved_worktree() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "ambiguous-reservation", &repo).await;
        let path = external_managed_worktree_path(
            manager.runtime_home(),
            &repo,
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "ambiguous-reservation:worktree",
                "ambiguous-reservation",
                &claimed.claim,
                repo.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        cleanup_and_retry_unpublished_product_creation(
            &manager,
            "ambiguous-reservation",
            &claimed.claim,
            &claimed.job,
            "test failure",
        )
        .await
        .unwrap();
        let job = db
            .get_product_creation_job("ambiguous-reservation")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "cleanup_ambiguous");
        assert!(job.last_error.unwrap().contains("test failure"));
        let reservations = db
            .get_product_creation_resource_reservations("ambiguous-reservation")
            .await
            .unwrap();
        assert_eq!(reservations.len(), 1);
        assert_eq!(reservations[0].resource_identity, path.to_str().unwrap());
        assert_ne!(reservations[0].status, "released");
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn unexpected_reservation_is_not_adopted_or_released() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "unexpected-reservation", &repo).await;
        let foreign = home.path().join("foreign");
        std::fs::create_dir(&foreign).unwrap();
        std::fs::write(foreign.join("valuable"), b"untouched").unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "unexpected-reservation:worktree",
                "unexpected-reservation",
                &claimed.claim,
                repo.to_str().unwrap(),
                foreign.to_str().unwrap(),
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        let error = process_claimed_product_creation(&manager, &claimed)
            .await
            .unwrap_err();
        assert!(error.contains("does not match"), "{error}");
        cleanup_and_retry_unpublished_product_creation(
            &manager,
            "unexpected-reservation",
            &claimed.claim,
            &claimed.job,
            &error,
        )
        .await
        .unwrap();
        let reservations = db
            .get_product_creation_resource_reservations("unexpected-reservation")
            .await
            .unwrap();
        assert_eq!(reservations[0].resource_identity, foreign.to_str().unwrap());
        assert_ne!(reservations[0].status, "released");
        assert_eq!(
            std::fs::read(foreign.join("valuable")).unwrap(),
            b"untouched"
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn legacy_identityless_pin_is_not_adopted_after_upgrade() {
        let (_directory, repo) = initialized_product_repository();
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("legacy.sqlite");
        let db = Database::open_creation_pre_source_identity_for_test(db_path.to_str().unwrap())
            .await
            .unwrap();
        let home = tempfile::tempdir().unwrap();
        let (oid, base) = strict_product_creation_pin(&repo).unwrap();
        let published_product = "legacy-published-product";
        let interrupted_product = "legacy-interrupted-product";
        let published_path = deterministic_worktree_path(repo.to_str().unwrap(), published_product);
        std::fs::create_dir_all(published_path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                published_path.to_str().unwrap(),
                &oid,
            ],
        )
        .unwrap();
        std::fs::write(
            published_path.join("published-user-data"),
            "preserve published work",
        )
        .unwrap();
        let published_path_str = published_path.to_str().unwrap().to_string();
        sqlx::query("INSERT INTO work_scopes (id, authority_kind, environment_kind, cwd, worktree_path, base_branch, created_at, updated_at) VALUES ('legacy-scope', 'restricted_explore', 'allocated_worktree', ?1, ?1, ?2, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z')")
            .bind(&published_path_str).bind(&base).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_conversations (id, kind, ordinary_lifecycle) VALUES (?1, 'ordinary', 'open')")
            .bind(published_product).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO conversations (id, product_conversation_id, work_scope_id, runtime_role, user_initiated, cm_kind, model, state_updated_at, created_at, updated_at) VALUES ('legacy-published-conversation', ?1, 'legacy-scope', 'user', 1, 'detached_product_creation', 'gpt-6.2-sol', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z')")
            .bind(published_product).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, published_product_id, published_conversation_id, accepted_at_unix_micros, updated_at_unix_micros, claim_generation, provisioning_stage) VALUES ('legacy-published-worker', ?1, ?2, 'inspect', 'phoenix-native', 'published', ?1, 'legacy-published-conversation', 0, 0, 1, 'finalize_publication')")
            .bind(published_product).bind(repo.to_str().unwrap()).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros, claim_generation, claim_worker_id, claim_token, claim_lease_until_unix_micros, pin_exact_checkout_oid, pin_logical_base, pin_freshness) VALUES ('legacy-pin', ?1, ?2, 'inspect', 'phoenix-native', 'claimed', 0, 0, 1, 'worker', 'token', 1, ?3, ?4, 'fresh')")
            .bind(interrupted_product).bind(repo.to_str().unwrap()).bind(&oid).bind(&base).execute(db.pool()).await.unwrap();
        let path = deterministic_worktree_path(repo.to_str().unwrap(), interrupted_product);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            &repo,
            &["worktree", "add", "--detach", path.to_str().unwrap(), &oid],
        )
        .unwrap();
        write_product_creation_owner_marker(&path, "legacy-owner").unwrap();
        std::fs::write(path.join("user-data"), "preserve").unwrap();
        sqlx::query("INSERT INTO product_creation_resource_reservations (id, request_id, generation, repository_identity, resource_identity, status, ownership_token, created_at_unix_micros, updated_at_unix_micros) VALUES ('legacy-pin:worktree', 'legacy-pin', 1, ?1, ?2, 'reserved', 'legacy-owner', 0, 0)")
            .bind(repo.to_str().unwrap()).bind(path.to_str().unwrap()).execute(db.pool()).await.unwrap();
        db.pool().close().await;
        drop(db);
        let db = Database::open(db_path.to_str().unwrap()).await.unwrap();
        phoenix_db::run_pending_migrations(db.pool()).await.unwrap();
        let applied: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM _migrations WHERE version = 227 AND name = 'product_creation_source_identity')",
        ).fetch_one(db.pool()).await.unwrap();
        assert!(applied);
        let environment =
            phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(home.path());
        let manager = Arc::new(RuntimeManager::new_with_message_retriever_and_runtime_env(
            db.clone(),
            Arc::new(ModelRegistry::new(&phoenix_llm::LlmConfig {
                openai_api_key: Some("test-key".into()),
                ..Default::default()
            })),
            Arc::new(db.fts_retriever()),
            PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
            &environment,
        ));
        let _reopened = manager
            .get_or_create("legacy-published-conversation")
            .await
            .unwrap();
        let (_, _, scope_environment) = db
            .get_conversation_work_scope_context("legacy-published-conversation")
            .await
            .unwrap();
        assert!(
            matches!(scope_environment, EnvironmentContext::AllocatedWorktree { cwd, worktree_path, .. } if cwd == published_path_str && worktree_path == published_path_str)
        );
        let restored = db
            .get_conversation("legacy-published-conversation")
            .await
            .unwrap();
        assert_eq!(restored.cwd, published_path_str);
        assert_eq!(
            std::fs::read_to_string(published_path.join("published-user-data")).unwrap(),
            "preserve published work"
        );
        let claimed = db
            .claim_product_creation(
                "legacy-pin",
                "replay-worker",
                "replay-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let before = crate::git_ops::run_git(&repo, &["status", "--porcelain=v1"]).unwrap();
        let error = process_claimed_product_creation(&manager, &claimed)
            .await
            .unwrap_err();
        assert!(error.contains("no source identity"), "{error}");
        cleanup_and_retry_unpublished_product_creation(
            &manager,
            "legacy-pin",
            &claimed.claim,
            &claimed.job,
            &error,
        )
        .await
        .unwrap();
        let job = db
            .get_product_creation_job("legacy-pin")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "cleanup_ambiguous");
        assert_eq!(job.pin_exact_checkout_oid.as_deref(), Some(oid.as_str()));
        assert!(job.published_conversation_id.is_none());
        assert!(db
            .product_creation_source_identity("legacy-pin")
            .await
            .unwrap()
            .is_none());
        let reservations = db
            .get_product_creation_resource_reservations("legacy-pin")
            .await
            .unwrap();
        assert_eq!(reservations.len(), 1);
        assert_ne!(reservations[0].status, "released");
        assert_eq!(
            reservations[0].ownership_token.as_deref(),
            Some("legacy-owner")
        );
        assert_eq!(
            std::fs::read_to_string(path.join("user-data")).unwrap(),
            "preserve"
        );
        assert_eq!(
            read_product_creation_owner_marker(&path)
                .unwrap()
                .as_deref(),
            Some("legacy-owner")
        );
        assert_eq!(
            crate::git_ops::run_git(&repo, &["status", "--porcelain=v1"]).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn pinned_source_missing_on_retry_is_not_recreated() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let mut claimed = accept_and_claim_product_at(&db, "pin-source-missing", &repo).await;
        let (oid, base) = strict_product_creation_pin(&repo).unwrap();
        let identity = phoenix_db::project_root_observation::checkout_identity(&repo).unwrap();
        assert!(db
            .pin_product_creation_with_source(
                "pin-source-missing",
                &claimed.claim,
                &oid,
                &base,
                repo.to_str().unwrap(),
                &identity,
            )
            .await
            .unwrap());
        claimed.job = db
            .get_product_creation_job("pin-source-missing")
            .await
            .unwrap()
            .unwrap();
        std::fs::rename(&repo, repo.with_extension("old")).unwrap();

        let error = process_claimed_product_creation(&manager, &claimed)
            .await
            .unwrap_err();
        assert!(
            error.contains("source identity requires manual recovery"),
            "{error}"
        );
        assert!(!repo.exists());
        cleanup_and_retry_unpublished_product_creation(
            &manager,
            "pin-source-missing",
            &claimed.claim,
            &claimed.job,
            &error,
        )
        .await
        .unwrap();
        let job = db
            .get_product_creation_job("pin-source-missing")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "cleanup_ambiguous");
        assert!(!repo.exists());
    }

    #[tokio::test]
    async fn pinned_source_replaced_before_reservation_is_not_adopted() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let mut claimed = accept_and_claim_product_at(&db, "pin-source-replaced", &repo).await;
        let (oid, base) = strict_product_creation_pin(&repo).unwrap();
        let identity = phoenix_db::project_root_observation::checkout_identity(&repo).unwrap();
        assert!(db
            .pin_product_creation_with_source(
                "pin-source-replaced",
                &claimed.claim,
                &oid,
                &base,
                repo.to_str().unwrap(),
                &identity
            )
            .await
            .unwrap());
        claimed.job = db
            .get_product_creation_job("pin-source-replaced")
            .await
            .unwrap()
            .unwrap();
        let old = repo.with_extension("old");
        std::fs::rename(&repo, &old).unwrap();
        crate::git_ops::run_git(
            old.parent().unwrap(),
            &[
                "clone",
                "--no-local",
                old.to_str().unwrap(),
                repo.to_str().unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(
            crate::git_ops::run_git(&repo, &["rev-parse", &oid])
                .unwrap()
                .trim(),
            oid
        );
        let error = process_claimed_product_creation(&manager, &claimed)
            .await
            .unwrap_err();
        assert!(
            error.contains("source identity requires manual recovery"),
            "{error}"
        );
        cleanup_and_retry_unpublished_product_creation(
            &manager,
            "pin-source-replaced",
            &claimed.claim,
            &claimed.job,
            &error,
        )
        .await
        .unwrap();
        assert!(db
            .get_product_creation_resource_reservations("pin-source-replaced")
            .await
            .unwrap()
            .is_empty());
        let job = db
            .get_product_creation_job("pin-source-replaced")
            .await
            .unwrap()
            .unwrap();
        assert!(job.published_conversation_id.is_none());
        assert_eq!(job.pin_exact_checkout_oid.as_deref(), Some(oid.as_str()));
        assert_eq!(job.status, "cleanup_ambiguous");
        assert_eq!(
            db.product_creation_source_identity("pin-source-replaced")
                .await
                .unwrap()
                .unwrap()
                .1,
            identity
        );
    }

    #[tokio::test]
    async fn missing_unowned_reservation_does_not_adopt_replaced_source() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let mut claimed =
            accept_and_claim_product_at(&db, "replaced-before-ownership", &repo).await;
        let (oid, base) = strict_product_creation_pin(&repo).unwrap();
        assert!(db
            .pin_product_creation_with_source(
                "replaced-before-ownership",
                &claimed.claim,
                &oid,
                &base,
                repo.to_str().unwrap(),
                &phoenix_db::project_root_observation::checkout_identity(&repo).unwrap(),
            )
            .await
            .unwrap());
        claimed.job = db
            .get_product_creation_job("replaced-before-ownership")
            .await
            .unwrap()
            .unwrap();
        let path = external_managed_worktree_path(
            manager.runtime_home(),
            &repo,
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "replaced-before-ownership:worktree",
                "replaced-before-ownership",
                &claimed.claim,
                repo.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        let old = repo.with_extension("old");
        std::fs::rename(&repo, &old).unwrap();
        crate::git_ops::run_git(
            old.parent().unwrap(),
            &[
                "clone",
                "--no-local",
                old.to_str().unwrap(),
                repo.to_str().unwrap(),
            ],
        )
        .unwrap();
        let error = process_claimed_product_creation(&manager, &claimed)
            .await
            .unwrap_err();
        assert!(error.contains("requires manual recovery"), "{error}");
        assert!(!path.exists());
        let job = db
            .get_product_creation_job("replaced-before-ownership")
            .await
            .unwrap()
            .unwrap();
        assert!(job.published_conversation_id.is_none());
        assert_ne!(
            db.get_product_creation_resource_reservations("replaced-before-ownership")
                .await
                .unwrap()[0]
                .status,
            "released"
        );
    }

    #[tokio::test]
    async fn missing_owned_replay_paths_are_retained_without_recreation() {
        for legacy in [false, true] {
            let (_directory, repo) = initialized_product_repository();
            let db = Database::open_in_memory().await.unwrap();
            let home = tempfile::tempdir().unwrap();
            let manager = test_runtime_manager(db.clone(), home.path());
            let claimed = accept_and_claim_product_at(&db, "missing-replay", &repo).await;
            let id = claimed.job.product_conversation_id.as_str();
            let path = if legacy {
                deterministic_worktree_path(repo.to_str().unwrap(), id)
            } else {
                external_managed_worktree_path(manager.runtime_home(), &repo, id).unwrap()
            };
            assert!(db
                .reserve_product_creation_resource(
                    "missing-replay:worktree",
                    "missing-replay",
                    &claimed.claim,
                    repo.to_str().unwrap(),
                    path.to_str().unwrap(),
                    phoenix_time::utc_now()
                )
                .await
                .unwrap());
            assert!(db
                .record_product_creation_resource_ownership(
                    "missing-replay",
                    &claimed.claim,
                    path.to_str().unwrap(),
                    "owner",
                    phoenix_time::utc_now()
                )
                .await
                .unwrap());
            let error = process_claimed_product_creation(&manager, &claimed)
                .await
                .unwrap_err();
            assert!(error.contains("requires manual recovery"), "{error}");
            cleanup_and_retry_unpublished_product_creation(
                &manager,
                "missing-replay",
                &claimed.claim,
                &claimed.job,
                &error,
            )
            .await
            .unwrap();
            let reservation = db
                .get_product_creation_resource_reservations("missing-replay")
                .await
                .unwrap()
                .pop()
                .unwrap();
            assert_ne!(reservation.status, "released");
            assert_eq!(reservation.ownership_token.as_deref(), Some("owner"));
            assert!(!path.exists());
            assert_eq!(
                db.get_product_creation_job("missing-replay")
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                "cleanup_ambiguous"
            );
        }
    }

    #[test]
    fn fresh_workspace_parent_creation_is_exclusive() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let checkout = workspace.join("checkout");
        ensure_workspace_parent_absent(&checkout).unwrap();
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("keep"), b"user data").unwrap();
        assert!(create_workspace_parent(&workspace).is_err());
        assert_eq!(std::fs::read(workspace.join("keep")).unwrap(), b"user data");

        let fresh = root.path().join("fresh");
        ensure_workspace_parent_absent(&fresh.join("checkout")).unwrap();
        create_workspace_parent(&fresh).unwrap();
        assert!(fresh.is_dir());
        assert!(create_workspace_parent(&fresh).is_err());
    }

    #[tokio::test]
    async fn fresh_external_workspace_rejects_parent_containing_separate_git_dir_main() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let git_storage = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "occupied-parent", &repo).await;
        let path = external_managed_worktree_path(
            home.path(),
            &repo,
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
        let workspace = path.parent().unwrap();
        let main = workspace.join("unrelated-main");
        std::fs::create_dir_all(&main).unwrap();
        let git_dir = git_storage.path().join("separate.git");
        crate::git_ops::run_git(
            &main,
            &["init", "--separate-git-dir", git_dir.to_str().unwrap()],
        )
        .unwrap();
        std::fs::write(main.join("keep"), b"user data").unwrap();
        let gitfile = std::fs::read(main.join(".git")).unwrap();

        let error = process_claimed_product_creation(&manager, &claimed)
            .await
            .unwrap_err();
        assert!(error.contains("workspace parent already exists"), "{error}");
        assert!(db
            .get_product_creation_resource_reservations("occupied-parent")
            .await
            .unwrap()
            .is_empty());
        assert!(db
            .get_product_creation_job("occupied-parent")
            .await
            .unwrap()
            .unwrap()
            .published_conversation_id
            .is_none());
        assert!(!path.exists());
        assert_eq!(std::fs::read(main.join("keep")).unwrap(), b"user data");
        assert_eq!(std::fs::read(main.join(".git")).unwrap(), gitfile);
        assert!(git_dir.is_dir());
    }

    #[tokio::test]
    async fn durable_external_reservation_reopens_existing_owned_worktree() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "external-replay", &repo).await;
        let path = external_managed_worktree_path(
            manager.runtime_home(),
            &repo,
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
        let (oid, _) = strict_product_creation_pin(&repo).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            &repo,
            &["worktree", "add", "--detach", path.to_str().unwrap(), &oid],
        )
        .unwrap();
        write_product_creation_owner_marker(&path, "replay-owner").unwrap();
        assert!(path.parent().unwrap().is_dir());
        assert!(db
            .reserve_product_creation_resource(
                "external-replay:worktree",
                "external-replay",
                &claimed.claim,
                repo.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "external-replay",
                &claimed.claim,
                path.to_str().unwrap(),
                "replay-owner",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_worktree_identity(
                "external-replay:worktree",
                &claimed.claim,
                &phoenix_db::project_root_observation::checkout_identity(&path).unwrap(),
            )
            .await
            .unwrap());
        let now = phoenix_time::utc_now();
        assert!(db
            .defer_contended_product_creation("external-replay", &claimed.claim, now)
            .await
            .unwrap());
        let retry = product_creation_job(&db, "external-replay").await;
        let claimed = db
            .claim_product_creation(
                "external-replay",
                "replay-worker",
                "replay-token",
                retry.retry_at.unwrap(),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        let _delivery_result = process_claimed_product_creation(&manager, &claimed).await;
        let job = db
            .get_product_creation_job("external-replay")
            .await
            .unwrap()
            .unwrap();
        let conversation = db
            .get_conversation(
                job.published_conversation_id
                    .as_ref()
                    .expect("replayed worktree was not published"),
            )
            .await
            .unwrap();
        assert_eq!(Path::new(&conversation.cwd), path);
        assert_eq!(
            read_product_creation_owner_marker(&path)
                .unwrap()
                .as_deref(),
            Some("replay-owner")
        );
    }

    #[tokio::test]
    async fn replay_rejects_replaced_recorded_worktree() {
        assert_replay_rejects_unproven_worktree(true).await;
    }

    #[tokio::test]
    async fn replay_rejects_worktree_without_recorded_identity() {
        assert_replay_rejects_unproven_worktree(false).await;
    }

    async fn assert_replay_rejects_unproven_worktree(replace: bool) {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "replaced-worktree", &repo).await;
        let path = external_managed_worktree_path(
            manager.runtime_home(),
            &repo,
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
        let (oid, _) = strict_product_creation_pin(&repo).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            &repo,
            &["worktree", "add", "--detach", path.to_str().unwrap(), &oid],
        )
        .unwrap();
        write_product_creation_owner_marker(&path, "owner").unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "replaced-worktree:worktree",
                "replaced-worktree",
                &claimed.claim,
                repo.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "replaced-worktree",
                &claimed.claim,
                path.to_str().unwrap(),
                "owner",
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        let original = path.with_extension("original");
        if replace {
            assert!(db
                .record_product_creation_worktree_identity(
                    "replaced-worktree:worktree",
                    &claimed.claim,
                    &phoenix_db::project_root_observation::checkout_identity(&path).unwrap(),
                )
                .await
                .unwrap());
            let gitfile = std::fs::read(path.join(".git")).unwrap();
            std::fs::rename(&path, &original).unwrap();
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join(".git"), gitfile).unwrap();
        }
        std::fs::write(path.join("foreign-data"), "preserve").unwrap();
        let error = process_claimed_product_creation(&manager, &claimed)
            .await
            .unwrap_err();
        let expected = if replace {
            "worktree identity requires manual recovery"
        } else {
            "existing worktree lacked recorded identity"
        };
        assert!(error.contains(expected), "{error}");
        assert!(path.join("foreign-data").exists());
        if replace {
            assert!(original.exists());
        }
        assert!(db
            .get_product_creation_job("replaced-worktree")
            .await
            .unwrap()
            .unwrap()
            .published_conversation_id
            .is_none());
    }

    #[tokio::test]
    async fn durable_legacy_reservation_reopens_existing_owned_worktree() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "legacy-reopen", &repo).await;
        let path = deterministic_worktree_path(
            repo.to_str().unwrap(),
            claimed.job.product_conversation_id.as_str(),
        );
        let (oid, _) = strict_product_creation_pin(&repo).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::git_ops::run_git(
            &repo,
            &["worktree", "add", "--detach", path.to_str().unwrap(), &oid],
        )
        .unwrap();
        write_product_creation_owner_marker(&path, "legacy-owner").unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "legacy-reopen:worktree",
                "legacy-reopen",
                &claimed.claim,
                repo.to_str().unwrap(),
                path.to_str().unwrap(),
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "legacy-reopen",
                &claimed.claim,
                path.to_str().unwrap(),
                "legacy-owner",
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_worktree_identity(
                "legacy-reopen:worktree",
                &claimed.claim,
                &phoenix_db::project_root_observation::checkout_identity(&path).unwrap(),
            )
            .await
            .unwrap());
        let _delivery_result = process_claimed_product_creation(&manager, &claimed).await;
        let job = db
            .get_product_creation_job("legacy-reopen")
            .await
            .unwrap()
            .unwrap();
        let conversation = db
            .get_conversation(
                job.published_conversation_id
                    .as_ref()
                    .expect("legacy worktree was not published"),
            )
            .await
            .unwrap();
        assert_eq!(Path::new(&conversation.cwd), path);
        assert_eq!(
            read_product_creation_owner_marker(&path)
                .unwrap()
                .as_deref(),
            Some("legacy-owner")
        );
        assert!(!home.path().join("Developer/Phoenix").exists());
    }

    #[tokio::test]
    async fn product_worker_materializes_persisted_pin_detached_without_changing_refs() {
        let (_directory, repo) = initialized_product_repository();
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let mut claimed = accept_and_claim_product_at(&db, "git-pin", repo.as_path()).await;
        let (oid, base) = strict_product_creation_pin(repo.as_path()).unwrap();
        assert_eq!(base, "main");
        assert_ne!(
            crate::git_ops::run_git(repo.as_path(), &["rev-parse", "HEAD"])
                .unwrap()
                .trim(),
            oid
        );
        assert!(db
            .pin_product_creation_with_source(
                "git-pin",
                &claimed.claim,
                &oid,
                &base,
                repo.to_str().unwrap(),
                &phoenix_db::project_root_observation::checkout_identity(&repo).unwrap(),
            )
            .await
            .unwrap());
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
        let worktree = external_managed_worktree_path(
            manager.runtime_home(),
            repo.as_path(),
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
        assert!(!worktree.parent().unwrap().exists());
        let result = Box::pin(process_product_creation_until_closed(&manager, claimed)).await;
        assert!(worktree.parent().unwrap().is_dir());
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let claimed = accept_and_claim_product_at(&db, "cancel-lock", repo.as_path()).await;
        let worktree = external_managed_worktree_path(
            manager.runtime_home(),
            repo.as_path(),
            claimed.job.product_conversation_id.as_str(),
        )
        .unwrap();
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

    #[tokio::test]
    async fn direct_product_creation_advances_noop_phases_in_sequence() {
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
    async fn forced_publication_deferral_wakes_and_serves_unrelated_work() {
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let intent = ProductCreationIntent {
            access_plan: None,
            origin: phoenix_db::ProductCreationOrigin::UserApi,
            cwd,
            objective: "inspect".into(),
            model: None,
            effort: None,
            llm_language: LlmLanguage::Caveman,
            images: Vec::new(),
            workspace: crate::db::ProductCreationWorkspace::default(),
        };
        db.accept_product_creation("forced-contention-wakeup", &intent)
            .await
            .unwrap();
        *TEST_PUBLICATION_CONTENTION.lock().unwrap() = Some("forced-contention-wakeup".into());
        manager.start_creation_worker().await.unwrap();
        let outcome = phoenix_time::timer::timeout(Duration::from_secs(120), async {
            let mut interval = phoenix_time::timer::interval(Duration::from_millis(100));
            loop {
                interval.tick().await;
                if product_creation_job(&db, "forced-contention-wakeup")
                    .await
                    .status
                    == "retry_scheduled"
                {
                    break;
                }
            }
            db.accept_product_creation("forced-contention-unrelated", &intent)
                .await
                .unwrap();
            manager.kick_creation_worker();
            loop {
                interval.tick().await;
                let first = product_creation_job(&db, "forced-contention-wakeup").await;
                let other = product_creation_job(&db, "forced-contention-unrelated").await;
                assert!(
                    first.published_conversation_id.is_none(),
                    "retry ran before unrelated work"
                );
                if other.published_conversation_id.is_some() {
                    break;
                }
            }
            loop {
                interval.tick().await;
                if product_creation_job(&db, "forced-contention-wakeup")
                    .await
                    .published_conversation_id
                    .is_some()
                {
                    break;
                }
            }
        })
        .await;
        stop_test_creation_worker(manager).await;
        outcome.expect("deferred publication must wake and finish after serving unrelated work");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn interrupted_supplied_preparation_fails_closed_after_reclaim() {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};

        #[cfg(target_os = "macos")]
        if std::env::var("PHOENIX_SUPPLIED_PROJECT_MAC_QUALIFICATION")
            .ok()
            .as_deref()
            != Some("1")
        {
            eprintln!("SKIP: set PHOENIX_SUPPLIED_PROJECT_MAC_QUALIFICATION=1 for hosted macOS qualification");
            return;
        }
        if std::env::var_os("PHOENIX_INTERRUPTED_SUPPLIED_CHILD").is_none() {
            let temp = tempfile::tempdir().unwrap();
            let marker = temp.path().join("completed");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runtime::creation_worker::product_creation_delivery_replay_tests::interrupted_supplied_preparation_fails_closed_after_reclaim",
                    "--nocapture",
                ])
                .env("PHOENIX_INTERRUPTED_SUPPLIED_CHILD", &marker)
                .env("PHOENIX_MANAGED_PROJECTS", "1")
                .spawn()
                .unwrap();
            let deadline = phoenix_time::Instant::now() + Duration::from_secs(120);
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if phoenix_time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("interrupted supplied preparation subprocess timed out");
                }
                // test-timing-allow: polling observes subprocess exit under a deadline.
                phoenix_time::timer::sleep(Duration::from_millis(50)).await;
            };
            assert!(status.success());
            assert!(
                marker.is_file(),
                "interrupted preparation test did not complete"
            );
            return;
        }
        assert!(super::super::managed_projects_enabled());
        for (root_count, uncertain_exists) in [(1, false), (1, true), (3, false), (3, true)] {
            let db = Database::open_in_memory().await.unwrap();
            let home = tempfile::tempdir().unwrap();
            let root = home.path().canonicalize().unwrap();
            let parent = root.join("composition-parent");
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&parent)
                .unwrap();
            let db = {
                #[cfg(target_os = "macos")]
                {
                    db.with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
                        .unwrap()
                }
                #[cfg(target_os = "linux")]
                {
                    db.with_qualification_composition_parent(&parent).unwrap()
                }
            };
            let manager = test_runtime_manager(db.clone(), &root);
            let repositories = root.join("repositories");
            std::fs::create_dir(&repositories).unwrap();
            let initialize_repository = |path: &Path| {
                std::fs::create_dir(path).unwrap();
                crate::git_ops::run_git(path, &["init", "-q"]).unwrap();
                crate::git_ops::run_git(
                    path,
                    &[
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=fixture@example.invalid",
                        "-c",
                        "commit.gpgSign=false",
                        "commit",
                        "--allow-empty",
                        "-m",
                        "initial",
                    ],
                )
                .unwrap();
                path.to_path_buf()
            };
            let repo_one = initialize_repository(&repositories.join("one"));
            let mut roots = vec![phoenix_db::ProjectBlueprintRoot {
                kind: phoenix_db::ProjectRootKind::GitCheckout,
                location: repo_one.to_string_lossy().into_owned(),
            }];
            let mut source_roots = vec![repo_one];
            if root_count == 3 {
                let repo_two = initialize_repository(&repositories.join("two"));
                roots.push(phoenix_db::ProjectBlueprintRoot {
                    kind: phoenix_db::ProjectRootKind::GitCheckout,
                    location: repo_two.to_string_lossy().into_owned(),
                });
                source_roots.push(repo_two);
                let shared = root.join("shared");
                std::fs::create_dir(&shared).unwrap();
                std::fs::write(shared.join("sentinel"), "keep shared").unwrap();
                roots.push(phoenix_db::ProjectBlueprintRoot {
                    kind: phoenix_db::ProjectRootKind::Directory,
                    location: shared.to_string_lossy().into_owned(),
                });
            }
            for root in &source_roots {
                std::fs::write(root.join("original-sentinel"), "keep checkout").unwrap();
            }
            db.insert_project_blueprint("p", "Project", &roots)
                .await
                .unwrap();
            let blueprint = db.get_project_blueprint("p").await.unwrap().unwrap();
            let capture =
                phoenix_db::project_root_observation::validate_project_capture(&blueprint).unwrap();
            let expected_roots: Vec<_> = roots
                .iter()
                .map(|root| {
                    (
                        match root.kind {
                            phoenix_db::ProjectRootKind::GitCheckout => "git_checkout",
                            phoenix_db::ProjectRootKind::Directory => "directory",
                        }
                        .to_owned(),
                        root.location.clone(),
                    )
                })
                .collect();
            let request_id = format!("interrupted-{root_count}-{uncertain_exists}");
            let intent = ProductCreationIntent {
                access_plan: None,
                origin: phoenix_db::ProductCreationOrigin::UserApi,
                cwd: source_roots[0].to_string_lossy().into_owned(),
                objective: "inspect".into(),
                model: None,
                effort: None,
                llm_language: LlmLanguage::Caveman,
                images: Vec::new(),
                workspace: crate::db::ProductCreationWorkspace::UseThisCheckout,
            };
            let control_id = format!("preparation-control-{root_count}-{uncertain_exists}");
            db.accept_managed_project_member_classified(
                &control_id,
                "p",
                &expected_roots,
                Some(&capture),
                |_| Ok(intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
            assert!(db
                .cancel_product_creation(&control_id, phoenix_time::utc_now())
                .await
                .unwrap());
            assert!(db
                .request_product_creation_deletion(&control_id, phoenix_time::utc_now())
                .await
                .unwrap());
            db.accept_managed_project_member_classified(
                &request_id,
                "p",
                &expected_roots,
                Some(&capture),
                |_| Ok(intent),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
            let first = db
                .claim_project_product_creation(
                    &request_id,
                    "first",
                    "first-token",
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(10),
                )
                .await
                .unwrap()
                .unwrap();
            let product_id =
                uuid::Uuid::parse_str(first.job.product_conversation_id.as_str()).unwrap();
            let destination = if root_count == 1 {
                source_roots[0].clone()
            } else {
                parent.join(product_id.to_string())
            };
            let custody = parent.join(format!("{product_id}-custody"));
            let uncertain = if root_count == 1 {
                &custody
            } else {
                &destination
            };
            if uncertain_exists {
                std::fs::create_dir(uncertain).unwrap();
                std::fs::write(uncertain.join("sentinel"), "keep original").unwrap();
            }
            let parent_identity = if root_count == 1 {
                None
            } else {
                let metadata = std::fs::metadata(&parent).unwrap();
                Some(format!("{}:{}", metadata.dev(), metadata.ino()))
            };
            // Persist the exact admission shape, then interrupt before identity recording.
            sqlx::query("INSERT INTO project_supplied_preparations (request_id, destination, parent_identity, custody_destination, generation, worker_id, claim_token) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")
                .bind(&request_id)
                .bind(destination.to_str().unwrap())
                .bind(parent_identity)
                .bind((root_count == 1).then(|| custody.to_string_lossy().into_owned()))
                .bind(first.claim.generation)
                .bind(&first.claim.worker_id)
                .bind(&first.claim.token)
                .execute(db.pool()).await.unwrap();
            sqlx::query("UPDATE product_creation_jobs SET claim_lease_until_unix_micros = 0 WHERE request_id = ?1")
                .bind(&request_id).execute(db.pool()).await.unwrap();
            drain_pending_jobs(&manager).await.unwrap();
            let result = db
                .get_product_creation_job(&request_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.status, "cleanup_ambiguous");
            assert!(result
                .last_error
                .as_ref()
                .unwrap()
                .contains("cannot safely retry"));
            let before = sqlx::query_as::<_, (String, i64, Option<String>, Option<i64>)>("SELECT status,claim_generation,last_error,deletion_requested_at_unix_micros FROM product_creation_jobs WHERE request_id=?1")
                .bind(&request_id).fetch_one(db.pool()).await.unwrap();
            assert!(!db
                .request_product_creation_deletion(&request_id, phoenix_time::utc_now())
                .await
                .unwrap());
            let after = sqlx::query_as::<_, (String, i64, Option<String>, Option<i64>)>("SELECT status,claim_generation,last_error,deletion_requested_at_unix_micros FROM product_creation_jobs WHERE request_id=?1")
                .bind(&request_id).fetch_one(db.pool()).await.unwrap();
            assert_eq!(before, after);
            let public_status = db
                .read_public_product_creation_status(&request_id)
                .await
                .unwrap()
                .unwrap();
            assert!(public_status.has_supplied_preparation);
            assert_eq!(uncertain.exists(), uncertain_exists);
            for root in &source_roots {
                assert_eq!(
                    std::fs::read(root.join("original-sentinel")).unwrap(),
                    b"keep checkout"
                );
            }
            if uncertain_exists {
                assert_eq!(
                    std::fs::read(uncertain.join("sentinel")).unwrap(),
                    b"keep original"
                );
            }
            if root_count == 3 {
                assert_eq!(
                    std::fs::read(root.join("shared/sentinel")).unwrap(),
                    b"keep shared"
                );
            }
            assert!(db
                .claim_project_product_creation(
                    &request_id,
                    "third",
                    "third-token",
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(10),
                )
                .await
                .unwrap()
                .is_none());
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM project_supplied_preparations WHERE request_id = ?1",
            )
            .bind(&request_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(count, 1);
            stop_test_creation_worker(manager).await;
        }
        std::fs::write(
            std::env::var_os("PHOENIX_INTERRUPTED_SUPPLIED_CHILD").unwrap(),
            "completed",
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn disabled_worker_leaves_managed_jobs_untouched_and_runs_ordinary() {
        if std::env::var_os("PHOENIX_MANAGED_DISABLED_WORKER_CHILD").is_none() {
            let temp = tempfile::tempdir().unwrap();
            let marker = temp.path().join("completed");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runtime::creation_worker::product_creation_delivery_replay_tests::disabled_worker_leaves_managed_jobs_untouched_and_runs_ordinary",
                    "--nocapture",
                ])
                .env("PHOENIX_MANAGED_DISABLED_WORKER_CHILD", &marker)
                .env_remove("PHOENIX_MANAGED_PROJECTS")
                .spawn()
                .unwrap();
            let deadline = phoenix_time::Instant::now() + Duration::from_secs(120);
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if phoenix_time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("disabled worker subprocess timed out");
                }
                // test-timing-allow: polling observes subprocess exit under a deadline.
                phoenix_time::timer::sleep(Duration::from_millis(50)).await;
            };
            assert!(status.success());
            assert!(marker.is_file(), "disabled worker test did not complete");
            return;
        }
        assert!(!super::super::managed_projects_enabled());
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
        let unusable = home.path().join("not-a-directory");
        std::fs::write(&unusable, "occupied").unwrap();
        let intent = ProductCreationIntent {
            access_plan: None,
            origin: phoenix_db::ProductCreationOrigin::UserApi,
            cwd: unusable.to_string_lossy().into_owned(),
            objective: "inspect".to_string(),
            model: None,
            effort: None,
            llm_language: LlmLanguage::Caveman,
            images: Vec::new(),
            workspace: crate::db::ProductCreationWorkspace::default(),
        };
        db.accept_product_creation("managed-accepted", &intent)
            .await
            .unwrap();
        seed_retry_identity_delivery(
            &db,
            &intent.cwd,
            "managed-delivery",
            "managed-conv",
            "inspect",
        )
        .await;
        sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES ('disabled-project', 'Disabled', 0)")
            .execute(db.pool()).await.unwrap();
        for request in ["managed-accepted", "managed-delivery"] {
            sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES (?1, 'disabled-project', 'managed')")
                .bind(request).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO managed_project_members (request_id) VALUES (?1)")
                .bind(request)
                .execute(db.pool())
                .await
                .unwrap();
        }
        sqlx::query("UPDATE product_creation_jobs SET claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL WHERE request_id = 'managed-delivery'")
            .execute(db.pool()).await.unwrap();
        let accepted_before = db
            .get_product_creation_job("managed-accepted")
            .await
            .unwrap()
            .unwrap();
        let delivery_before = db
            .get_product_creation_job("managed-delivery")
            .await
            .unwrap()
            .unwrap();
        db.accept_product_creation("ordinary-control", &intent)
            .await
            .unwrap();
        drain_pending_jobs(&manager).await.unwrap();
        assert_eq!(
            db.get_product_creation_job("managed-accepted")
                .await
                .unwrap()
                .unwrap(),
            accepted_before
        );
        assert_eq!(
            db.get_product_creation_job("managed-delivery")
                .await
                .unwrap()
                .unwrap(),
            delivery_before
        );
        let ordinary = db
            .get_product_creation_job("ordinary-control")
            .await
            .unwrap()
            .unwrap();
        assert!(ordinary.claim_generation > 0);
        assert!(ordinary.status == "retry_scheduled" || ordinary.status == "failed");
        assert!(ordinary.published_conversation_id.is_none());
        assert_eq!(
            ordinary.provisioning_stage,
            phoenix_db::ProductCreationProvisioningStage::ValidateIntent
        );
        std::fs::write(
            std::env::var_os("PHOENIX_MANAGED_DISABLED_WORKER_CHILD").unwrap(),
            "completed",
        )
        .unwrap();
    }

    #[tokio::test]
    async fn scheduler_discovers_accepted_job_without_request_wake() {
        let db = Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db, home.path());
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
        phoenix_db::list_write::query("UPDATE product_creation_jobs SET objective_origin = 'historical_internal', objective_source_product_conversation_id = 'pc_source', objective_source_transcript_id = char(9), objective_source_message_id = 'message', objective_source_tool_use_id = 'tool' WHERE request_id = 'historical-origin-job'")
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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db, home.path());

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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());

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
        let home = tempfile::tempdir().unwrap();
        let manager = test_runtime_manager(db.clone(), home.path());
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
    fn repository_discovery_preserves_trailing_whitespace() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repository ");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir(root.path().join("repository")).unwrap();
        crate::git_ops::run_git(&repo, &["init"]).unwrap();
        let discovered = discover_product_repository(&repo).unwrap().unwrap();
        assert_eq!(Path::new(&discovered), repo.canonicalize().unwrap());
        assert!(validate_existing_worktree(&repo).is_ok());
    }

    #[test]
    fn repository_discovery_rejects_non_utf8_checkout() {
        use std::os::unix::ffi::OsStringExt;
        let root = tempfile::tempdir().unwrap();
        let repo = root
            .path()
            .join(std::ffi::OsString::from_vec(b"repository-\xff".to_vec()));
        if !create_non_utf8_fixture_dir(&repo) {
            return;
        }
        crate::git_ops::run_git(&repo, &["init"]).unwrap();
        assert!(discover_product_repository(&repo)
            .unwrap_err()
            .contains("UTF-8"));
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

        assert!(verify_existing_product_creation_staging(
            repo.path().to_str().unwrap(),
            &path,
            oid.trim(),
            Some("owner-token")
        )
        .is_err());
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
    async fn cleanup_waits_for_inflight_materialization_before_inspection() {
        let repo = initialized_repo();
        let path = repo.path().join(".phoenix/worktrees/inflight");
        let lock = RepositoryMutationLock::acquire(repo.path()).unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn({
            let path = path.clone();
            let repo = repo.path().to_path_buf();
            async move {
                cleanup_unpublished_product_staging_path_with_hook(
                    path.to_str(),
                    repo.to_str(),
                    Some("owner-token"),
                    move || {
                        let _ = entered_tx.send(());
                    },
                )
                .await
                .unwrap()
                .unwrap()
            }
        });
        entered_rx.await.unwrap();
        assert!(!task.is_finished());
        add_detached_worktree(repo.path(), &path);
        write_product_creation_owner_marker(&path, "owner-token").unwrap();
        drop(lock);
        assert_eq!(task.await.unwrap(), StagingCleanupOutcome::Cleaned);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn absent_staging_resource_is_ambiguous() {
        let root = initialized_repo();
        let path = root.path().join("absent");

        let outcome = cleanup_unpublished_product_staging_path(
            Some(path.to_string_lossy().as_ref()),
            Some(root.path().to_string_lossy().as_ref()),
            Some("owner-token"),
        )
        .await
        .unwrap()
        .unwrap();

        assert_eq!(
            outcome,
            StagingCleanupOutcome::OwnershipConflict(
                StagingOwnershipConflict::MissingReservedResource
            )
        );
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

    #[cfg(unix)]
    #[test]
    fn cleanup_preserves_damaged_regular_file_and_dangling_link() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("checkout");
        std::fs::write(&target, b"evidence").unwrap();
        assert!(remove_owned_worktree_for_cleanup("unused", &target).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"evidence");
        std::fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(root.path().join("missing"), &target).unwrap();
        assert!(remove_owned_worktree_for_cleanup("unused", &target).is_err());
        assert!(std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
    }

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
        let status = phoenix_core::git::command()
            .args(["init", "--quiet"])
            .current_dir(repo.path())
            .status()
            .unwrap();
        assert!(status.success());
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
        let status = phoenix_core::git::command()
            .args(["init", "--quiet"])
            .current_dir(repo.path())
            .status()
            .unwrap();
        assert!(status.success());
        let repo_path = repo.path().to_string_lossy().to_string();
        let first = RepositoryMutationLock::acquire(std::path::Path::new(&repo_path)).unwrap();
        let (second, _) = RepositoryMutationLock::open_file(
            std::path::Path::new(&repo_path),
            std::time::Duration::from_secs(30),
        )
        .unwrap();

        assert!(second.try_lock_exclusive().is_err());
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
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_dir() || metadata.file_type().is_symlink() => {
            return Err(format!(
                "Cleanup target is not an owned directory: {}",
                path.display()
            ));
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!(
                "Cannot inspect cleanup target {}: {error}",
                path.display()
            ));
        }
        _ => {}
    }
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
        git_common_dir_for_repository_root(cwd)
            .and_then(|value| {
                value.canonicalize().map_err(|error| {
                    format!("could not canonicalize Git common directory: {error}")
                })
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
    let detected = git_path_output(
        path,
        &["rev-parse", "--show-toplevel"],
        Duration::from_secs(30),
    )
    .map_err(|_| {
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
    if detected != expected {
        return Err((
            format!(
                "Existing worktree path {} resolves to unexpected git root {}",
                path.display(),
                detected.display()
            ),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn create_workspace_parent(workspace: &Path) -> Result<(), String> {
    std::fs::create_dir(workspace).map_err(|error| {
        format!(
            "could not create workspace parent {}: {error}",
            workspace.display()
        )
    })
}

fn ensure_workspace_parent_absent(path: &Path) -> Result<(), String> {
    let workspace = path.parent().ok_or("worktree path lacked parent")?;
    match std::fs::symlink_metadata(workspace) {
        Ok(_) => Err(format!(
            "workspace parent already exists: {}",
            workspace.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "cannot inspect workspace parent {}: {error}",
            workspace.display()
        )),
    }
}

fn external_managed_worktree_path(
    home: &Path,
    repository: &Path,
    conversation_id: &str,
) -> Result<PathBuf, String> {
    use std::os::unix::ffi::OsStrExt;
    let mut components = Path::new(conversation_id).components();
    if !matches!(components.next(), Some(std::path::Component::Normal(_)))
        || components.next().is_some()
    {
        return Err("invalid workspace identity".to_string());
    }
    let mut path = home
        .canonicalize()
        .map_err(|error| format!("cannot resolve runtime home: {error}"))?;
    let repository = repository
        .canonicalize()
        .map_err(|error| format!("cannot resolve input repository: {error}"))?;
    for component in ["Developer", "Phoenix", conversation_id, "checkout"] {
        path.push(component);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "workspace path contains a symlink: {}",
                    path.display()
                ));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(format!(
                    "workspace path is not a directory: {}",
                    path.display()
                ));
            }
            Ok(_) => {
                path = path.canonicalize().map_err(|error| {
                    format!("cannot resolve workspace path {}: {error}", path.display())
                })?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "cannot inspect workspace path {}: {error}",
                    path.display()
                ));
            }
        }
    }
    let workspace = path.parent().ok_or("external workspace has no parent")?;
    let registered =
        crate::git_ops::run_git_bytes(&repository, &["worktree", "list", "--porcelain", "-z"])?;
    let main_checkout = registered
        .split(|byte| *byte == 0)
        .next()
        .and_then(|record| record.strip_prefix(b"worktree "))
        .ok_or("could not identify the repository's main checkout")?;
    let main_checkout = PathBuf::from(std::ffi::OsStr::from_bytes(main_checkout))
        .canonicalize()
        .map_err(|error| format!("cannot resolve repository main checkout: {error}"))?;
    for root in [&repository, &main_checkout] {
        if workspace.starts_with(root) || root.starts_with(workspace) {
            return Err("external workspace overlaps an input repository checkout".to_string());
        }
    }
    for ancestor in workspace.ancestors() {
        match std::fs::symlink_metadata(ancestor.join(".git")) {
            Ok(_) => {
                return Err("external workspace is inside an existing Git checkout".to_string());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "cannot inspect workspace ancestor {}: {error}",
                    ancestor.display()
                ));
            }
        }
    }
    if path.to_str().is_none() {
        return Err("worktree path is not valid UTF-8".to_string());
    }
    Ok(path)
}

fn deterministic_worktree_path(repo_root: &str, conv_id: &str) -> std::path::PathBuf {
    let root = Path::new(repo_root);
    let anchor = git_common_dir_for_repository_root(root)
        .ok()
        .and_then(|common| {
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
