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
    for ancestor in reference.ancestors() {
        if resolved_path(ancestor).is_ok_and(|path| path.starts_with(&target)) {
            return Ok(true);
        }
    }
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
    for ancestor in reference.ancestors() {
        if resolved_path(ancestor).is_ok_and(|path| path.starts_with(&target)) {
            return Ok(true);
        }
    }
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
        let parent_first_sql = "SELECT p.request_id,p.destination FROM project_parent_first_preparations p JOIN product_creation_jobs j ON j.request_id=p.request_id WHERE j.published_conversation_id IS NULL UNION ALL SELECT p.request_id,p.destination || '-custody' FROM project_parent_first_preparations p WHERE p.checkout_is_root=1 ORDER BY 1,2";
        // Only migration tests can open a database without applying migration 248.
        #[cfg(test)]
        let parent_first_sql = {
            let checkout_root_migrated: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM _migrations WHERE version = 248)")
                    .fetch_one(&mut *connection)
                    .await?;
            if checkout_root_migrated {
                parent_first_sql
            } else {
                "SELECT p.request_id,p.destination FROM project_parent_first_preparations p JOIN product_creation_jobs j ON j.request_id=p.request_id WHERE j.published_conversation_id IS NULL ORDER BY p.request_id"
            }
        };
        let parent_first = sqlx::query_as(parent_first_sql)
            .fetch_all(&mut *connection)
            .await?;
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
    #[cfg(test)]
    pub(crate) fn rows(&self) -> &[(String, String, i64, Option<String>, String)] {
        &self.0
    }
}

impl ReferenceSnapshot {
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn read(connection: &mut sqlx::SqliteConnection) -> crate::DbResult<Self> {
        let invalid_project_capture: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
                 SELECT 1 FROM product_creation_projects p \
                 LEFT JOIN product_creation_jobs j ON j.request_id = p.request_id \
                 LEFT JOIN named_projects n ON n.id = p.project_id \
                 LEFT JOIN product_creation_project_roots r ON r.request_id = p.request_id \
                 WHERE j.request_id IS NULL OR n.id IS NULL \
                    OR j.status IN ('accepted', 'claimed', 'retry_scheduled') \
                    OR (j.status IN ('cancelling', 'deletion_pending', 'cleanup_ambiguous', 'failed') AND ( \
                        EXISTS (SELECT 1 FROM product_creation_resource_reservations q WHERE q.request_id = j.request_id AND q.status <> 'released') \
                        OR EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = j.request_id) \
                        OR EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = j.request_id) \
                        OR EXISTS (SELECT 1 FROM project_parent_first_preparations f WHERE f.request_id = j.request_id))) \
                    OR EXISTS (SELECT 1 FROM work_scopes s WHERE s.lifecycle = 'active' AND s.project_mapping_request_id = p.request_id) \
                 GROUP BY p.request_id \
                 HAVING j.request_id IS NULL OR n.id IS NULL OR j.project_capture_required <> 1 \
                    OR count(r.ordinal) = 0 OR min(r.ordinal) <> 0 OR max(r.ordinal) <> count(r.ordinal) - 1 \
                    OR (p.expected_root_count IS NOT NULL AND (typeof(p.expected_root_count) <> 'integer' OR p.expected_root_count <= 0 OR count(r.ordinal) <> p.expected_root_count)) \
                    OR (p.expected_root_count IS NOT NULL AND p.git_policy = 'managed' AND EXISTS (SELECT 1 FROM project_parent_first_preparations f WHERE f.request_id = p.request_id) AND ( \
                        sum(CASE WHEN r.kind = 'git_checkout' AND length(trim(r.checkout_identity)) > 0 AND length(trim(r.git_dir_identity)) > 0 AND length(trim(r.common_dir_identity)) > 0 THEN 1 ELSE 0 END) = 0 \
                        OR sum(CASE WHEN r.kind = 'directory' THEN 1 ELSE 0 END) <> CASE WHEN p.expected_root_count = 1 THEN 0 ELSE 1 END \
                        OR sum(CASE WHEN r.kind = 'directory' AND length(trim(r.directory_identity)) > 0 THEN 1 ELSE 0 END) <> CASE WHEN p.expected_root_count = 1 THEN 0 ELSE 1 END \
                        OR (p.expected_root_count = 1 AND EXISTS (SELECT 1 FROM project_parent_first_preparations f WHERE f.request_id = p.request_id AND (f.shared_link_attempted <> 0 OR f.shared_link_identity IS NOT NULL))) \
                        OR sum(CASE WHEN r.kind = 'git_checkout' AND (coalesce(length(trim(r.checkout_identity)), 0) = 0 OR coalesce(length(trim(r.git_dir_identity)), 0) = 0 OR coalesce(length(trim(r.common_dir_identity)), 0) = 0) THEN 1 ELSE 0 END) > 0 \
                        OR EXISTS (SELECT 1 FROM project_parent_first_preparations f JOIN product_creation_project_root_starts st ON st.request_id = f.request_id LEFT JOIN product_creation_project_roots g ON g.request_id = st.request_id AND g.ordinal = st.ordinal AND g.kind = 'git_checkout' LEFT JOIN product_creation_resource_reservations q ON q.id = st.reservation_id AND q.request_id = st.request_id WHERE f.request_id = p.request_id AND (g.ordinal IS NULL OR q.id IS NULL OR ((f.checkout_is_root=0 AND q.resource_identity <> f.destination || '/' || st.ordinal || '-managed') OR (f.checkout_is_root=1 AND (p.expected_root_count IS NOT 1 OR st.ordinal<>0 OR q.resource_identity<>f.destination))) OR q.repository_identity <> g.resolved_path OR q.generation > j.claim_generation)) \
                        OR EXISTS (SELECT 1 FROM product_creation_resource_reservations q LEFT JOIN product_creation_project_root_starts st ON st.reservation_id = q.id AND st.request_id = q.request_id WHERE q.request_id = p.request_id AND st.reservation_id IS NULL) \
                        OR EXISTS (SELECT 1 FROM product_creation_resource_reservations q JOIN product_creation_project_root_starts st ON st.reservation_id = q.id JOIN product_creation_project_roots g ON g.request_id = st.request_id AND g.ordinal = st.ordinal LEFT JOIN product_creation_project_physical_evidence e ON e.reservation_id = q.id WHERE q.request_id = p.request_id AND ((q.status = 'present' AND e.reservation_id IS NULL) OR (e.reservation_id IS NOT NULL AND (q.status NOT IN ('present', 'cleanup_required', 'released') OR e.common_identity <> g.common_dir_identity OR EXISTS (SELECT 1 FROM project_parent_first_preparations f WHERE f.request_id=q.request_id AND f.checkout_is_root=1 AND f.directory_identity IS NOT e.checkout_identity))))) \
                        OR (EXISTS (SELECT 1 FROM work_scopes scope WHERE scope.lifecycle = 'active' AND scope.project_mapping_request_id = p.request_id) AND NOT EXISTS (SELECT 1 FROM valid_project_workspace_custody v JOIN work_scopes scope ON scope.id = v.work_scope_id WHERE scope.lifecycle = 'active' AND v.request_id = p.request_id)) \
                    )) \
                    OR (p.expected_root_count IS NULL AND NOT ( \
                        (p.git_policy = 'managed' AND count(r.ordinal) = 2 \
                         AND EXISTS (SELECT 1 FROM product_creation_project_roots g WHERE g.request_id = p.request_id AND g.ordinal = 0 AND g.kind = 'git_checkout') \
                         AND EXISTS (SELECT 1 FROM product_creation_project_roots d WHERE d.request_id = p.request_id AND d.ordinal = 1 AND d.kind = 'directory') \
                         AND EXISTS (SELECT 1 FROM work_scopes s JOIN work_scope_environments env ON env.work_scope_id = s.id JOIN project_workspace_preparations w ON w.request_id = p.request_id AND w.destination = env.cwd AND w.directory_identity IS NOT NULL \
                             JOIN project_workspace_preparation_roots g ON g.request_id = p.request_id AND g.ordinal = 0 AND g.exposure = '0-managed' \
                             JOIN project_workspace_preparation_roots d ON d.request_id = p.request_id AND d.ordinal = 1 AND d.exposure = '1-shared' \
                             JOIN product_creation_project_physical_evidence e ON e.reservation_id = w.reservation_id AND e.checkout_identity = g.target_identity \
                             JOIN product_creation_project_roots root ON root.request_id = p.request_id AND root.ordinal = 1 AND root.directory_identity = d.target_identity \
                             WHERE s.lifecycle = 'active' AND s.project_mapping_request_id = p.request_id \
                               AND (SELECT count(*) FROM project_workspace_preparation_roots m WHERE m.request_id = p.request_id) = 2)) \
                        OR (p.git_policy = 'managed' AND count(r.ordinal) = 2 \
                         AND EXISTS (SELECT 1 FROM product_creation_project_roots g WHERE g.request_id = p.request_id AND g.ordinal = 0 AND g.kind = 'git_checkout') \
                         AND EXISTS (SELECT 1 FROM product_creation_project_roots d WHERE d.request_id = p.request_id AND d.ordinal = 1 AND d.kind = 'directory') \
                         AND EXISTS (SELECT 1 FROM work_scopes s JOIN work_scope_environments env ON env.work_scope_id = s.id \
                             JOIN project_parent_first_preparations f ON f.request_id = p.request_id AND f.destination = env.cwd AND f.directory_identity IS NOT NULL AND f.shared_link_identity IS NOT NULL \
                             JOIN product_creation_project_root_starts st ON st.request_id = p.request_id AND st.ordinal = 0 \
                             JOIN product_creation_project_roots source ON source.request_id = p.request_id AND source.ordinal = 0 AND source.kind = 'git_checkout' \
                             JOIN product_creation_resource_reservations q ON q.id = st.reservation_id AND q.request_id = p.request_id AND q.status = 'present' AND q.resource_identity = f.destination || '/0-managed' AND q.repository_identity = source.resolved_path \
                             JOIN product_creation_project_physical_evidence e ON e.reservation_id = q.id AND e.common_identity = source.common_dir_identity \
                             WHERE s.lifecycle = 'active' AND s.project_mapping_request_id = p.request_id)) \
                        OR (p.git_policy = 'managed' AND count(r.ordinal) = 2 \
                         AND j.status IN ('claimed', 'retry_scheduled', 'cancelling', 'deletion_pending', 'cleanup_ambiguous', 'failed') \
                         AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL \
                         AND EXISTS (SELECT 1 FROM product_creation_project_roots g WHERE g.request_id = p.request_id AND g.ordinal = 0 AND g.kind = 'git_checkout' AND length(trim(g.checkout_identity)) > 0 AND length(trim(g.git_dir_identity)) > 0 AND length(trim(g.common_dir_identity)) > 0) \
                         AND EXISTS (SELECT 1 FROM product_creation_project_roots d WHERE d.request_id = p.request_id AND d.ordinal = 1 AND d.kind = 'directory' AND length(trim(d.directory_identity)) > 0) \
                         AND EXISTS (SELECT 1 FROM project_parent_first_preparations f WHERE f.request_id = p.request_id \
                             AND f.generation > 0 AND f.generation <= j.claim_generation \
                             AND length(trim(f.worker_id)) > 0 AND length(trim(f.claim_token)) > 0 \
                             AND (j.status <> 'claimed' OR f.generation <> j.claim_generation OR (f.worker_id = j.claim_worker_id AND f.claim_token = j.claim_token)) \
                             AND (j.staging_path IS NULL OR j.staging_path = f.destination) \
                             AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts st LEFT JOIN product_creation_resource_reservations q ON q.id = st.reservation_id WHERE st.request_id = p.request_id AND (st.ordinal <> 0 OR q.id IS NULL OR q.request_id <> p.request_id OR q.resource_identity <> f.destination || '/0-managed' OR q.repository_identity <> (SELECT g.resolved_path FROM product_creation_project_roots g WHERE g.request_id = p.request_id AND g.ordinal = 0) OR q.generation > j.claim_generation)) \
                             AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations q LEFT JOIN product_creation_project_root_starts st ON st.reservation_id = q.id AND st.request_id = p.request_id WHERE q.request_id = p.request_id AND (st.reservation_id IS NULL OR q.resource_identity <> f.destination || '/0-managed')) \
                             AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations q ON q.id = e.reservation_id JOIN product_creation_project_roots g ON g.request_id = p.request_id AND g.ordinal = 0 WHERE q.request_id = p.request_id AND (q.status NOT IN ('present', 'cleanup_required', 'released') OR e.common_identity <> g.common_dir_identity)) \
                             AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations q LEFT JOIN product_creation_project_physical_evidence e ON e.reservation_id = q.id WHERE q.request_id = p.request_id AND q.status = 'present' AND e.reservation_id IS NULL))) \
                        OR (p.git_policy = 'direct' \
                            AND EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = p.request_id) \
                            AND count(r.ordinal) = 2 \
                            AND EXISTS (SELECT 1 FROM product_creation_project_roots g WHERE g.request_id = p.request_id AND g.ordinal = 0 AND g.kind = 'git_checkout') \
                            AND EXISTS (SELECT 1 FROM product_creation_project_roots d WHERE d.request_id = p.request_id AND d.ordinal = 1 AND d.kind = 'directory')) \
                    )) \
                    OR sum(CASE WHEN typeof(r.ordinal) <> 'integer' OR r.kind IS NULL OR r.kind NOT IN ('git_checkout', 'directory') OR r.location IS NULL OR length(trim(r.location)) = 0 OR r.resolved_path IS NULL OR length(trim(r.resolved_path)) = 0 THEN 1 ELSE 0 END) > 0 \
             ) OR EXISTS ( \
                 SELECT 1 FROM product_creation_project_roots r \
                 LEFT JOIN product_creation_projects p ON p.request_id = r.request_id \
                 LEFT JOIN product_creation_jobs j ON j.request_id = r.request_id \
                 WHERE p.request_id IS NULL OR j.request_id IS NULL \
             ) OR EXISTS ( \
                 SELECT 1 FROM product_creation_jobs j LEFT JOIN product_creation_projects p ON p.request_id = j.request_id \
                 WHERE j.project_capture_required = 1 AND p.request_id IS NULL \
             ) OR EXISTS ( \
                 SELECT 1 FROM work_scopes s LEFT JOIN product_creation_projects p ON p.request_id = s.project_mapping_request_id \
                 WHERE s.lifecycle = 'active' AND s.project_mapping_request_id IS NOT NULL AND p.request_id IS NULL \
             )",
        )
        .fetch_one(&mut *connection)
        .await?;
        if invalid_project_capture {
            return Err(crate::DbError::Serialization(
                "Project capture is missing, incomplete, or has unknown original root count; custody cannot be established".into(),
            ));
        }
        let rows = sqlx::query_as(
            "SELECT 'job-cwd', j.request_id, -1, j.request_id, j.cwd \
             FROM product_creation_jobs j \
             WHERE j.status IN ('accepted', 'claimed', 'retry_scheduled') \
               AND NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = j.request_id) \
             UNION ALL \
             SELECT 'job-project-root', r.request_id, r.ordinal, r.request_id, r.resolved_path \
             FROM product_creation_project_roots r JOIN product_creation_jobs j ON j.request_id = r.request_id \
             JOIN product_creation_projects p ON p.request_id = r.request_id \
             WHERE j.status IN ('accepted', 'claimed', 'retry_scheduled') \
                OR (j.status IN ('cancelling', 'deletion_pending', 'cleanup_ambiguous', 'failed') AND ( \
                    EXISTS (SELECT 1 FROM product_creation_resource_reservations q WHERE q.request_id = j.request_id AND q.status <> 'released') \
                    OR EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = j.request_id) \
                    OR EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = j.request_id) \
                    OR EXISTS (SELECT 1 FROM project_parent_first_preparations f WHERE f.request_id = j.request_id))) \
             UNION ALL \
             SELECT 'job-root', r.request_id, r.ordinal, r.request_id, r.resolved_path \
             FROM product_creation_project_roots r JOIN product_creation_jobs j ON j.request_id = r.request_id \
             WHERE j.status IN ('accepted', 'claimed', 'retry_scheduled') \
               AND NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = r.request_id) \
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
        for (kind, id, ordinal, owner, reference) in &self.0 {
            if (kind == "job-project-root" || kind == "scope-project-root")
                && !Path::new(reference).is_absolute()
            {
                return Err(format!("invalid custody reference: {kind}"));
            }
            let own_pending_input =
                kind.starts_with("job-") && owner.as_deref() == Some(request_id);
            if !own_pending_input
                && target_contains_reference(target, Path::new(reference))
                    .map_err(|_| format!("custody reference resolution failed: kind={kind}, id={id}, ordinal={ordinal}; inspect target and referenced path"))?
            {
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
        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::create_dir(outside.join("nested")).unwrap();
        let link_out = checkout.join("link-out");
        std::os::unix::fs::symlink(&outside, &link_out).unwrap();
        assert!(target_contains_reference(&checkout, &link_out).unwrap());
        assert!(target_contains_reference(&checkout, &link_out.join("nested")).unwrap());
        assert!(reservation_contains_reference(&checkout, &link_out.join("nested")).unwrap());
        assert!(!target_contains_reference(&checkout, &outside.join("nested")).unwrap());
        assert!(!reservation_contains_reference(&checkout, &outside.join("nested")).unwrap());
    }
}
