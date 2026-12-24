use std::path::{Component, Path, PathBuf};

/// Resolve existing components, including symlinks, without requiring a reserved
/// destination to have been materialized yet.
fn resolved_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("input path is not absolute: {}", path.display()));
    }
    let mut resolved = PathBuf::from("/");
    let mut missing = false;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                resolved.push(name);
                if !missing {
                    match std::fs::symlink_metadata(&resolved) {
                        Ok(_) => {
                            resolved = std::fs::canonicalize(&resolved).map_err(|e| {
                                format!("cannot resolve {}: {e}", resolved.display())
                            })?;
                            if !std::fs::metadata(&resolved)
                                .map_err(|e| format!("cannot inspect {}: {e}", resolved.display()))?
                                .is_dir()
                            {
                                return Err(format!("not a directory: {}", resolved.display()));
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing = true,
                        Err(e) => {
                            return Err(format!("cannot inspect {}: {e}", resolved.display()))
                        }
                    }
                }
            }
            Component::Prefix(_) | Component::CurDir | Component::ParentDir => {
                return Err(format!("invalid input path: {}", path.display()));
            }
        }
    }
    Ok(resolved)
}

/// Whether deleting `target` would remove `reference` on ordinary local layouts.
pub(crate) fn target_contains_reference(target: &Path, reference: &Path) -> Result<bool, String> {
    let target = resolved_path(target)?;
    let reference = match resolved_path(reference) {
        Ok(reference) => reference,
        Err(error) => {
            let (Some(parent), Some(name)) = (reference.parent(), reference.file_name()) else {
                return Err(error);
            };
            let candidate = resolved_path(parent)?.join(name);
            let metadata = std::fs::symlink_metadata(&candidate).map_err(|_| error.clone())?;
            if metadata.is_file() {
                return Ok(candidate.starts_with(target));
            }
            if metadata.file_type().is_symlink() {
                let destination = std::fs::read_link(&candidate).map_err(|_| error.clone())?;
                let destination = if destination.is_absolute() {
                    destination
                } else {
                    candidate
                        .parent()
                        .ok_or_else(|| error.clone())?
                        .join(destination)
                };
                return Ok(candidate.starts_with(&target)
                    || resolved_path(&destination)?.starts_with(target));
            }
            return Err(error);
        }
    };
    Ok(reference.starts_with(target))
}

fn reservation_contains_reference(target: &Path, reference: &Path) -> Result<bool, String> {
    let target = match resolved_path(target) {
        Ok(path) => path,
        Err(error) => {
            let Some(parent) = target.parent() else {
                return Err(error);
            };
            let Some(name) = target.file_name() else {
                return Err(error);
            };
            let parent = resolved_path(parent)?;
            let candidate = parent.join(name);
            match std::fs::symlink_metadata(&candidate) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    match std::fs::canonicalize(&candidate) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => candidate,
                        _ => return Err(error),
                    }
                }
                Ok(metadata) if metadata.is_file() => candidate,
                _ => return Err(error),
            }
        }
    };
    let reference = resolved_path(reference)?;
    Ok(reference.starts_with(target))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReservationSnapshot {
    reservations: Vec<(String, String, String, i64, String, i64)>,
    reservation_events: i64,
    legacy_reservations: Vec<(String, String, i64, String, String, String)>,
    parent_first: Vec<(String, String)>,
}

impl ReservationSnapshot {
    pub(crate) async fn read(connection: &mut sqlx::SqliteConnection) -> Result<Self, sqlx::Error> {
        let rows = sqlx::query_as(
            "SELECT r.id, r.request_id, r.resource_identity, r.generation, r.status, r.updated_at_unix_micros \
             FROM product_creation_resource_reservations r \
             JOIN product_creation_jobs j ON j.request_id = r.request_id \
             WHERE j.published_conversation_id IS NULL \
             ORDER BY r.id",
        )
        .fetch_all(&mut *connection)
        .await?;
        let legacy_reservations = sqlx::query_as(
            "SELECT id, job_id, generation, resource_identity, status, updated_at FROM conversation_creation_resource_reservations WHERE status <> 'released' ORDER BY id",
        ).fetch_all(&mut *connection).await?;
        let parent_first = sqlx::query_as("SELECT p.request_id,p.destination FROM project_parent_first_preparations p JOIN product_creation_jobs j ON j.request_id=p.request_id WHERE j.published_conversation_id IS NULL ORDER BY p.request_id")
            .fetch_all(&mut *connection).await?;
        let reservation_events = sqlx::query_scalar(
            "SELECT reservation_events FROM product_creation_custody_epoch WHERE singleton = 1",
        )
        .fetch_one(connection)
        .await?;
        Ok(Self {
            reservations: rows,
            reservation_events,
            legacy_reservations,
            parent_first,
        })
    }

    pub(crate) fn parent_first_target_conflicts(
        &self,
        request_id: &str,
        target: &Path,
    ) -> Result<bool, String> {
        for (owner, path) in &self.parent_first {
            if owner != request_id
                && (target_contains_reference(target, Path::new(path))?
                    || reservation_contains_reference(Path::new(path), target)?)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn target_conflicts(&self, request_id: &str, target: &Path) -> Result<bool, String> {
        for (_, owner, path, _, status, _) in &self.reservations {
            if owner != request_id
                && status != "released"
                && (target_contains_reference(target, Path::new(path))?
                    || reservation_contains_reference(Path::new(path), target)?)
            {
                return Ok(true);
            }
        }
        if self.parent_first_target_conflicts(request_id, target)? {
            return Ok(true);
        }
        for (_, _, _, path, _, _) in &self.legacy_reservations {
            if target_contains_reference(target, Path::new(path))?
                || reservation_contains_reference(Path::new(path), target)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn conflicts(&self, request_id: &str, inputs: &[&Path]) -> Result<bool, String> {
        for (_, owner, target, _, status, _) in &self.reservations {
            if owner == request_id || status == "released" {
                continue;
            }
            for input in inputs {
                if reservation_contains_reference(Path::new(target), input)? {
                    return Ok(true);
                }
            }
        }
        for (owner, target) in &self.parent_first {
            if owner == request_id {
                continue;
            }
            for input in inputs {
                if reservation_contains_reference(Path::new(target), input)? {
                    return Ok(true);
                }
            }
        }
        for (_, _, _, target, _, _) in &self.legacy_reservations {
            for input in inputs {
                if reservation_contains_reference(Path::new(target), input)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

pub(crate) fn project_input_conflict(
    reservations: &ReservationSnapshot,
    request_id: &str,
    capture: Option<&crate::project_root_observation::ValidatedProjectCapture>,
) -> Result<bool, String> {
    let capture = capture.ok_or_else(|| "validated Project capture required".to_string())?;
    capture.verify_current()?;
    let inputs: Vec<&Path> = capture
        .roots()
        .iter()
        .map(|root| Path::new(&root.2))
        .collect();
    reservations.conflicts(request_id, &inputs)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReferenceSnapshot(Vec<(String, String, i64, Option<String>, String)>);

impl ReferenceSnapshot {
    pub(crate) async fn read(connection: &mut sqlx::SqliteConnection) -> Result<Self, sqlx::Error> {
        let rows = sqlx::query_as(
            "SELECT 'job-cwd', j.request_id, -1, j.request_id, j.cwd \
             FROM product_creation_jobs j \
             WHERE j.status IN ('accepted', 'claimed', 'retry_scheduled') \
             UNION ALL \
             SELECT 'job-root', r.request_id, r.ordinal, r.request_id, r.resolved_path \
             FROM product_creation_project_roots r JOIN product_creation_jobs j ON j.request_id = r.request_id \
             WHERE j.status IN ('accepted', 'claimed', 'retry_scheduled') \
             UNION ALL \
             SELECT 'scope-cwd', s.id, -1, s.project_mapping_request_id, e.cwd \
             FROM work_scopes s JOIN work_scope_environments e ON e.work_scope_id = s.id \
             WHERE s.lifecycle = 'active' AND e.cwd IS NOT NULL \
             UNION ALL \
             SELECT 'scope-worktree', s.id, -1, s.project_mapping_request_id, e.worktree_path \
             FROM work_scopes s JOIN work_scope_environments e ON e.work_scope_id = s.id \
             WHERE s.lifecycle = 'active' AND e.worktree_path IS NOT NULL \
             UNION ALL \
             SELECT 'scope-project-root', s.id, r.ordinal, s.project_mapping_request_id, r.resolved_path \
             FROM work_scopes s JOIN product_creation_project_roots r ON r.request_id = s.project_mapping_request_id \
             WHERE s.lifecycle = 'active' \
             UNION ALL \
             SELECT 'member-override', c.id, -1, s.project_mapping_request_id, c.sub_agent_cwd_override \
             FROM conversations c JOIN work_scopes s ON s.id = c.work_scope_id \
             WHERE s.lifecycle = 'active' AND c.sub_agent_cwd_override IS NOT NULL \
             ORDER BY 1, 2, 3, 4, 5",
        )
        .fetch_all(connection)
        .await?;
        Ok(Self(rows))
    }

    pub(crate) fn conflicts(&self, request_id: &str, target: &Path) -> Result<bool, String> {
        for (kind, _, _, owner, reference) in &self.0 {
            let own_pending_input =
                kind.starts_with("job-") && owner.as_deref() == Some(request_id);
            if !own_pending_input && target_contains_reference(target, Path::new(reference))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

const PREFLIGHT_MAX_ATTEMPTS: usize = 8;

pub(crate) async fn reservation_preflight<F>(
    pool: &sqlx::SqlitePool,
    mut validate: F,
) -> crate::DbResult<(sqlx::Transaction<'_, sqlx::Sqlite>, Result<bool, String>)>
where
    F: FnMut(&ReservationSnapshot) -> Result<bool, String>,
{
    for _ in 0..PREFLIGHT_MAX_ATTEMPTS {
        let mut read_tx = pool.begin().await?;
        let before = ReservationSnapshot::read(&mut read_tx).await?;
        read_tx.rollback().await?;
        let result = validate(&before);
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        if ReservationSnapshot::read(&mut tx).await? == before {
            return Ok((tx, result));
        }
        tx.rollback().await?;
    }
    Err(crate::DbError::CreationCustodyContended)
}

pub(crate) async fn custody_preflight<F>(
    pool: &sqlx::SqlitePool,
    mut validate: F,
) -> crate::DbResult<(sqlx::Transaction<'_, sqlx::Sqlite>, Result<bool, String>)>
where
    F: FnMut(&ReferenceSnapshot, &ReservationSnapshot) -> Result<bool, String>,
{
    for _ in 0..PREFLIGHT_MAX_ATTEMPTS {
        let mut read_tx = pool.begin().await?;
        let references = ReferenceSnapshot::read(&mut read_tx).await?;
        let reservations = ReservationSnapshot::read(&mut read_tx).await?;
        read_tx.rollback().await?;
        let result = validate(&references, &reservations);
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        if ReferenceSnapshot::read(&mut tx).await? == references
            && ReservationSnapshot::read(&mut tx).await? == reservations
        {
            return Ok((tx, result));
        }
        tx.rollback().await?;
    }
    Err(crate::DbError::CreationCustodyContended)
}

pub(crate) async fn reference_preflight<F>(
    pool: &sqlx::SqlitePool,
    mut validate: F,
) -> crate::DbResult<(sqlx::Transaction<'_, sqlx::Sqlite>, Result<bool, String>)>
where
    F: FnMut(&ReferenceSnapshot) -> Result<bool, String>,
{
    for _ in 0..PREFLIGHT_MAX_ATTEMPTS {
        let mut read_tx = pool.begin().await?;
        let before = ReferenceSnapshot::read(&mut read_tx).await?;
        read_tx.rollback().await?;
        let result = validate(&before);
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        if ReferenceSnapshot::read(&mut tx).await? == before {
            return Ok((tx, result));
        }
        tx.rollback().await?;
    }
    Err(crate::DbError::CreationCustodyContended)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directional_relationship_handles_absent_destinations_and_siblings() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("checkout");
        assert!(target_contains_reference(&target, &target.join("nested")).unwrap());
        assert!(!target_contains_reference(&target, &root.path().join("checkout-other")).unwrap());
        assert!(!target_contains_reference(&target, root.path()).unwrap());
    }

    #[test]
    fn parent_first_intent_fences_other_requests_before_materialization() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("workspace");
        let sibling = root.path().join("other");
        let snapshot = ReservationSnapshot {
            reservations: Vec::new(),
            reservation_events: 0,
            legacy_reservations: Vec::new(),
            parent_first: vec![("owner".into(), parent.to_str().unwrap().into())],
        };

        assert!(!snapshot.target_conflicts("owner", &parent).unwrap());
        assert!(!snapshot
            .parent_first_target_conflicts("owner", &parent.join("0-managed"))
            .unwrap());
        assert!(snapshot
            .parent_first_target_conflicts("other", &parent.join("0-managed"))
            .unwrap());
        assert!(snapshot.target_conflicts("other", &parent).unwrap());
        assert!(snapshot
            .target_conflicts("other", &parent.join("child"))
            .unwrap());
        assert!(snapshot.target_conflicts("other", root.path()).unwrap());
        assert!(!snapshot.target_conflicts("other", &sibling).unwrap());
        assert!(!snapshot.conflicts("owner", &[&parent]).unwrap());
        assert!(snapshot
            .conflicts("other", &[&parent.join("child")])
            .unwrap());
        assert!(!snapshot.conflicts("other", &[&sibling]).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn damaged_leaf_does_not_block_unrelated_references() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("checkout");
        let sibling = root.path().join("sibling");
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(&target, "replacement").unwrap();
        assert!(!reservation_contains_reference(&target, &sibling).unwrap());
        assert!(reservation_contains_reference(&target, &target).is_err());
        std::fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(root.path().join("missing"), &target).unwrap();
        assert!(!reservation_contains_reference(&target, &sibling).unwrap());
        assert!(reservation_contains_reference(&target, &target).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_references_isolate_damaged_disjoint_leaves_but_keep_conflicts() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("checkout");
        std::fs::create_dir(&target).unwrap();
        let damaged = root.path().join("damaged");
        std::fs::write(&damaged, "keep").unwrap();
        assert!(!target_contains_reference(&target, &damaged).unwrap());
        let inside = target.join("damaged");
        std::fs::write(&inside, "keep").unwrap();
        assert!(target_contains_reference(&target, &inside).unwrap());
        std::fs::remove_file(&damaged).unwrap();
        std::os::unix::fs::symlink(root.path().join("missing"), &damaged).unwrap();
        assert!(!target_contains_reference(&target, &damaged).unwrap());
        std::fs::remove_file(&damaged).unwrap();
        std::os::unix::fs::symlink(target.join("missing"), &damaged).unwrap();
        assert!(target_contains_reference(&target, &damaged).unwrap());
        assert!(target_contains_reference(&damaged, &inside).is_err());
        assert!(target_contains_reference(&target, &root.path().join("damaged/nested")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_aliases_resolve_before_comparison() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&checkout, &alias).unwrap();
        assert!(target_contains_reference(&checkout, &alias).unwrap());
        assert!(target_contains_reference(&alias, &checkout.join("future")).unwrap());
    }
}
