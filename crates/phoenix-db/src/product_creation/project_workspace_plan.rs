use super::*;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// Durable destinations for one accepted request, in accepted ordinal order.
/// This is a plan, not evidence that anything exists or is owned on disk.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectWorkspacePlan {
    pub request_id: String,
    pub project_id: String,
    /// Composed root for multiple roots, checkout for one managed root, absent for one shared root.
    pub owned_workspace_path: Option<String>,
    pub roots: Vec<PlannedProjectRoot>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedProjectRoot {
    pub ordinal: i64,
    pub intent: ProjectRootIntent,
    /// Actual path made available to the conversation, not the target of a shared link.
    pub exposure_path: String,
    pub managed_checkout_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedProjectWorkspacePaths {
    /// Required for multiple roots, absent for a single root (whose layout is derived).
    pub composed_workspace_path: Option<String>,
    pub roots: Vec<ProposedProjectRootPaths>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedProjectRootPaths {
    pub ordinal: i64,
    /// Required for multiple roots, absent for a single root (whose exposure is derived).
    pub exposure_path: Option<String>,
    /// Required for an unreserved managed root, ignored for an already reserved managed root,
    /// and forbidden for shared roots.
    pub managed_checkout_path: Option<String>,
}

impl Database {
    /// Load or establish the complete path plan in one live-claim-fenced transaction.
    /// `propose` is synchronous and must only calculate paths (no I/O or effects). It is never
    /// called on replay. Its second argument is the existing reservation destination by ordinal.
    /// The returned paths, not the proposal, are authoritative on both first planning and replay.
    pub async fn load_or_create_project_workspace_plan(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        propose: impl FnOnce(
            &AcceptedProjectWorkspace,
            &[Option<String>],
        ) -> DbResult<ProposedProjectWorkspacePaths>,
    ) -> DbResult<ProjectWorkspacePlan> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let capture = Self::accepted_project_workspace_on(&mut tx, request_id)
            .await?
            .ok_or_else(|| invalid("request has no accepted Project workspace"))?;
        validate_capture(&capture)?;
        let reserved = reserved_destinations(&mut tx, request_id, claim, &capture).await?;
        let stored = Self::project_workspace_plan_on(&mut tx, request_id, &capture).await?;
        let is_new = stored.is_none();
        let plan = match stored {
            Some(plan) => plan,
            None => build_plan(
                request_id,
                &capture,
                &reserved,
                propose(&capture, &reserved)?,
            )?,
        };
        let owned_paths = validate_plan(&plan, request_id, &capture, &reserved)?;
        let foreign: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM product_creation_resource_reservations
             WHERE request_id <> ?1 AND status <> 'released'
               AND resource_identity IN (SELECT value FROM json_each(?2)))",
        )
        .bind(request_id)
        .bind(serde_json::to_string(&owned_paths).map_err(|error| serialization(&error))?)
        .fetch_one(&mut *tx)
        .await?;
        if foreign {
            return Err(invalid("destination has a foreign reservation"));
        }
        // Recheck the server clock after planning, including time spent in the proposal.
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        if is_new {
            sqlx::query(
                "INSERT INTO project_workspace_plans
                 (request_id, project_id, owned_workspace_path, root_count)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .bind(request_id)
            .bind(&plan.project_id)
            .bind(&plan.owned_workspace_path)
            .bind(i64::try_from(plan.roots.len()).map_err(|_| invalid("too many planned roots"))?)
            .execute(&mut *tx)
            .await?;
            for root in &plan.roots {
                sqlx::query(
                    "INSERT INTO project_workspace_plan_roots
                     (request_id, ordinal, exposure_path, managed_checkout_path)
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .bind(request_id)
                .bind(root.ordinal)
                .bind(&root.exposure_path)
                .bind(&root.managed_checkout_path)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(plan)
    }

    pub(super) async fn project_workspace_plan_on(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        request_id: &str,
        capture: &AcceptedProjectWorkspace,
    ) -> DbResult<Option<ProjectWorkspacePlan>> {
        let parent = sqlx::query(
            "SELECT project_id, owned_workspace_path, root_count
             FROM project_workspace_plans WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(parent) = parent else {
            return Ok(None);
        };
        let project_id: String = parent.try_get("project_id")?;
        if project_id != capture.project_id {
            return Err(invalid(
                "persisted Project plan disagrees with accepted workspace",
            ));
        }
        let owned_workspace_path: Option<String> = parent.try_get("owned_workspace_path")?;
        let root_count: i64 = parent.try_get("root_count")?;
        let rows = sqlx::query(
            "SELECT ordinal, exposure_path, managed_checkout_path
             FROM project_workspace_plan_roots WHERE request_id = ?1 ORDER BY ordinal",
        )
        .bind(request_id)
        .fetch_all(&mut **tx)
        .await?;
        if i64::try_from(rows.len()).ok() != Some(root_count) || rows.len() != capture.roots.len() {
            return Err(invalid(
                "persisted Project plan disagrees with accepted roots",
            ));
        }
        let roots = rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                let ordinal: i64 = row.try_get("ordinal")?;
                if usize::try_from(ordinal).ok() != Some(index) {
                    return Err(invalid("persisted Project plan has invalid root ordinal"));
                }
                Ok(PlannedProjectRoot {
                    ordinal,
                    intent: capture.roots[index].clone(),
                    exposure_path: row.try_get("exposure_path")?,
                    managed_checkout_path: row.try_get("managed_checkout_path")?,
                })
            })
            .collect::<DbResult<Vec<_>>>()?;
        Ok(Some(ProjectWorkspacePlan {
            request_id: request_id.to_owned(),
            project_id,
            owned_workspace_path,
            roots,
        }))
    }
}

async fn reserved_destinations(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    request_id: &str,
    claim: &ProductCreationClaim,
    capture: &AcceptedProjectWorkspace,
) -> DbResult<Vec<Option<String>>> {
    // Include both all rows owned by the job (unexpected ones fail closed) and any foreign
    // row using one of its expected keys. The accepted pin need not exist until reservation.
    let rows = sqlx::query(
        "SELECT r.id, r.request_id, r.generation, r.repository_identity, r.resource_identity,
                r.status, r.ownership_token, root.ordinal, root.exact_checkout_oid
         FROM product_creation_resource_reservations r
         LEFT JOIN product_creation_project_roots root
           ON root.request_id = ?1 AND r.id = ?1 || ':project-root:' || root.ordinal
         WHERE r.request_id = ?1 OR r.id IN (
             SELECT ?1 || ':project-root:' || ordinal FROM product_creation_project_roots
             WHERE request_id = ?1
         )",
    )
    .bind(request_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut destinations = vec![None; capture.roots.len()];
    let mut seen = HashSet::new();
    for row in rows {
        let reservation = parse_product_creation_resource_reservation_row(&row)?;
        let ordinal: Option<i64> = row.try_get("ordinal")?;
        let index = ordinal
            .and_then(|ordinal| usize::try_from(ordinal).ok())
            .filter(|&i| i < capture.roots.len())
            .ok_or_else(|| invalid("unexpected Project reservation key"))?;
        let ProjectRootIntent::ManagedGit { resolved, .. } = &capture.roots[index] else {
            return Err(invalid("reservation for a shared Project root"));
        };
        let pin: Option<String> = row.try_get("exact_checkout_oid")?;
        if reservation.request_id != request_id
            || &reservation.repository_identity != resolved
            || !(1..=claim.generation).contains(&reservation.generation)
            || !matches!(reservation.status.as_str(), "reserved" | "present")
            || reservation
                .ownership_token
                .as_deref()
                .is_none_or(|token| token.trim().is_empty())
            || pin.is_none()
            || destinations[index].is_some()
            || !seen.insert(reservation.resource_identity.clone())
        {
            return Err(invalid("inconsistent Project managed root reservation"));
        }
        absolute_path(&reservation.resource_identity)?;
        destinations[index] = Some(reservation.resource_identity);
    }
    Ok(destinations)
}

fn build_plan(
    request_id: &str,
    capture: &AcceptedProjectWorkspace,
    reserved: &[Option<String>],
    proposed: ProposedProjectWorkspacePaths,
) -> DbResult<ProjectWorkspacePlan> {
    let composed = capture.roots.len() > 1;
    if proposed.roots.len() != capture.roots.len()
        || proposed.composed_workspace_path.is_some() != composed
    {
        return Err(invalid(
            "proposal does not cover the accepted Project layout",
        ));
    }
    let mut owned_workspace_path = proposed.composed_workspace_path;
    let mut roots = Vec::with_capacity(capture.roots.len());
    for (index, ((intent, reserved), paths)) in capture
        .roots
        .iter()
        .zip(reserved)
        .zip(proposed.roots)
        .enumerate()
    {
        let ordinal = i64::try_from(index).map_err(|_| invalid("too many Project roots"))?;
        if paths.ordinal != ordinal || paths.exposure_path.is_some() != composed {
            return Err(invalid("invalid Project proposal ordinal or exposure"));
        }
        let managed_checkout_path = if matches!(intent, ProjectRootIntent::ManagedGit { .. }) {
            Some(
                reserved
                    .clone()
                    .or(paths.managed_checkout_path)
                    .ok_or_else(|| invalid("missing managed checkout destination"))?,
            )
        } else {
            if paths.managed_checkout_path.is_some() {
                return Err(invalid(
                    "shared Project root cannot have a checkout destination",
                ));
            }
            None
        };
        let exposure_path = paths.exposure_path.unwrap_or_else(|| {
            managed_checkout_path
                .as_deref()
                .unwrap_or_else(|| root_source(intent).0)
                .to_owned()
        });
        if !composed {
            owned_workspace_path.clone_from(&managed_checkout_path);
        }
        roots.push(PlannedProjectRoot {
            ordinal,
            intent: intent.clone(),
            exposure_path,
            managed_checkout_path,
        });
    }
    Ok(ProjectWorkspacePlan {
        request_id: request_id.into(),
        project_id: capture.project_id.clone(),
        owned_workspace_path,
        roots,
    })
}

fn validate_capture(capture: &AcceptedProjectWorkspace) -> DbResult<()> {
    for (index, intent) in capture.roots.iter().enumerate() {
        let (source, identity) = root_source(intent);
        let source = absolute_path(source)?;
        if [&identity.device, &identity.file, &identity.birth]
            .iter()
            .any(|value| value.trim().is_empty())
            || capture.roots[..index].iter().any(|prior| {
                let (prior, prior_identity) = root_source(prior);
                // Device and file identify aliases even if birth evidence disagrees.
                (prior_identity.device == identity.device && prior_identity.file == identity.file)
                    || overlaps(source, Path::new(prior))
            })
        {
            return Err(invalid(
                "invalid or duplicate captured Project root identity",
            ));
        }
    }
    Ok(())
}

fn validate_plan<'a>(
    plan: &'a ProjectWorkspacePlan,
    request_id: &str,
    capture: &AcceptedProjectWorkspace,
    reserved: &[Option<String>],
) -> DbResult<HashSet<&'a str>> {
    if plan.request_id != request_id
        || plan.project_id != capture.project_id
        || plan.roots.len() != capture.roots.len()
    {
        return Err(invalid(
            "stored Project plan does not match accepted capture",
        ));
    }
    let composed = plan.roots.len() > 1;
    let workspace = plan
        .owned_workspace_path
        .as_deref()
        .map(absolute_path)
        .transpose()?;
    let mut owned_paths = HashSet::new();
    let mut exposures = HashSet::new();
    let mut checkouts: Vec<&Path> = Vec::new();
    if composed {
        let workspace_path = plan
            .owned_workspace_path
            .as_deref()
            .ok_or_else(|| invalid("missing composed workspace destination"))?;
        validate_owned_path(Path::new(workspace_path), capture)?;
        owned_paths.insert(workspace_path);
    }
    for (index, ((root, intent), reserved)) in plan
        .roots
        .iter()
        .zip(&capture.roots)
        .zip(reserved)
        .enumerate()
    {
        if usize::try_from(root.ordinal).ok() != Some(index)
            || &root.intent != intent
            || root.managed_checkout_path.is_some()
                != matches!(intent, ProjectRootIntent::ManagedGit { .. })
            || reserved
                .as_ref()
                .is_some_and(|path| root.managed_checkout_path.as_ref() != Some(path))
        {
            return Err(invalid(
                "Project plan root does not match capture or reservation",
            ));
        }
        let exposure = absolute_path(&root.exposure_path)?;
        let checkout = root
            .managed_checkout_path
            .as_deref()
            .map(absolute_path)
            .transpose()?;
        if composed {
            if exposure.parent() != workspace || !exposures.insert(exposure) {
                return Err(invalid(
                    "Project exposure is not a unique direct child of its workspace",
                ));
            }
            owned_paths.insert(root.exposure_path.as_str());
        } else if workspace != checkout
            || exposure != checkout.unwrap_or_else(|| Path::new(root_source(intent).0))
        {
            return Err(invalid(
                "single-root Project layout disagrees with its root role",
            ));
        }
        if let (Some(path), Some(checkout)) = (&root.managed_checkout_path, checkout) {
            validate_owned_path(checkout, capture)?;
            if checkouts.iter().any(|prior| overlaps(prior, checkout))
                || (composed
                    && workspace.is_some_and(|workspace| overlaps(workspace, checkout))
                    && checkout != exposure)
            {
                return Err(invalid("overlapping Project checkout destinations"));
            }
            checkouts.push(checkout);
            owned_paths.insert(path.as_str());
        }
    }
    Ok(owned_paths)
}

fn root_source(
    intent: &ProjectRootIntent,
) -> (&str, &crate::project_root_capture::DirectoryIdentity) {
    match intent {
        ProjectRootIntent::ManagedGit {
            resolved, identity, ..
        }
        | ProjectRootIntent::SharedGit {
            resolved, identity, ..
        }
        | ProjectRootIntent::SharedDirectory {
            resolved, identity, ..
        } => (resolved, identity),
    }
}

fn validate_owned_path(path: &Path, capture: &AcceptedProjectWorkspace) -> DbResult<()> {
    if path.parent().is_none()
        || capture.roots.iter().any(|intent| {
            let source = Path::new(root_source(intent).0);
            // Existing Git worktree paths may sit beneath a managed source checkout. Never
            // cover a source itself or allocate owned destinations inside shared roots.
            source.starts_with(path)
                || (!matches!(intent, ProjectRootIntent::ManagedGit { .. })
                    && path.starts_with(source))
        })
    {
        return Err(invalid("Project destination overlaps a captured source"));
    }
    Ok(())
}

fn absolute_path(value: &str) -> DbResult<&Path> {
    let path = Path::new(value);
    if !path.is_absolute()
        || value.contains('\0')
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
    {
        return Err(invalid("Project paths must be normalized absolute paths"));
    }
    Ok(path)
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn invalid(message: &str) -> DbError {
    DbError::ProductCreationIntentInvalid(message.into())
}

fn serialization(error: &serde_json::Error) -> DbError {
    DbError::Serialization(format!("Project workspace plan: {error}"))
}
