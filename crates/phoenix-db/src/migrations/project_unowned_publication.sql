DROP VIEW valid_project_workspace_bindings;
CREATE VIEW valid_project_workspace_bindings AS
SELECT scope.id AS work_scope_id, capture.request_id, capture.project_id, prep.destination
FROM work_scopes scope
JOIN product_creation_projects capture ON capture.request_id = scope.project_mapping_request_id AND capture.git_policy = 'managed'
JOIN product_creation_jobs job ON job.request_id = capture.request_id AND job.status IN ('delivery_pending', 'published')
    AND job.published_product_id = job.product_conversation_id
JOIN conversations member ON member.id = job.published_conversation_id
    AND member.product_conversation_id = job.published_product_id
    AND member.work_scope_id = scope.id AND member.runtime_role = 'user'
    AND ((job.status = 'delivery_pending' AND member.archived = 1) OR job.status = 'published')
    AND member.parent_conversation_id IS NULL AND member.sub_agent_cwd_override IS NULL
    AND NOT EXISTS (SELECT 1 FROM conversations other WHERE other.work_scope_id = scope.id AND other.id <> member.id)
JOIN project_workspace_preparations prep ON prep.request_id = capture.request_id AND prep.directory_identity IS NOT NULL
JOIN product_creation_project_root_starts start ON start.request_id = capture.request_id AND start.ordinal = 0 AND start.reservation_id = prep.reservation_id
JOIN product_creation_resource_reservations reservation ON reservation.id = prep.reservation_id AND reservation.request_id = capture.request_id AND reservation.status = 'present'
JOIN product_creation_project_physical_evidence evidence ON evidence.reservation_id = prep.reservation_id
JOIN product_creation_project_roots managed ON managed.request_id = capture.request_id AND managed.ordinal = 0 AND managed.kind = 'git_checkout'
JOIN product_creation_project_roots shared ON shared.request_id = capture.request_id AND shared.ordinal = 1 AND shared.kind = 'directory'
JOIN project_workspace_preparation_roots managed_mapping ON managed_mapping.request_id = capture.request_id AND managed_mapping.ordinal = 0 AND managed_mapping.exposure = '0-managed' AND managed_mapping.target_identity = evidence.checkout_identity
JOIN project_workspace_preparation_roots shared_mapping ON shared_mapping.request_id = capture.request_id AND shared_mapping.ordinal = 1 AND shared_mapping.exposure = '1-shared' AND shared_mapping.target_identity = shared.directory_identity
WHERE scope.environment_kind = 'unowned_cwd' AND scope.cwd = prep.destination AND scope.worktree_path IS NULL
  AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id) = 2
  AND (SELECT count(*) FROM project_workspace_preparation_roots r WHERE r.request_id = capture.request_id) = 2
UNION ALL
SELECT scope.id AS work_scope_id, capture.request_id, capture.project_id, prep.destination
FROM work_scopes scope
JOIN product_creation_projects capture ON capture.request_id = scope.project_mapping_request_id AND capture.git_policy = 'direct'
JOIN product_creation_jobs job ON job.request_id = capture.request_id AND job.status IN ('delivery_pending', 'published')
    AND job.published_product_id = job.product_conversation_id
JOIN conversations member ON member.id = job.published_conversation_id
    AND member.product_conversation_id = job.published_product_id
    AND member.work_scope_id = scope.id AND member.runtime_role = 'user'
    AND ((job.status = 'delivery_pending' AND member.archived = 1) OR job.status = 'published')
    AND member.parent_conversation_id IS NULL AND member.sub_agent_cwd_override IS NULL
    AND NOT EXISTS (SELECT 1 FROM conversations other WHERE other.work_scope_id = scope.id AND other.id <> member.id)
JOIN project_unowned_preparations prep ON prep.request_id = capture.request_id
    AND prep.directory_identity IS NOT NULL AND prep.checkout_link_identity IS NOT NULL AND prep.shared_link_identity IS NOT NULL
JOIN product_creation_project_roots checkout_root ON checkout_root.request_id = capture.request_id AND checkout_root.ordinal = 0 AND checkout_root.kind = 'git_checkout'
JOIN product_creation_project_roots shared_root ON shared_root.request_id = capture.request_id AND shared_root.ordinal = 1 AND shared_root.kind = 'directory'
WHERE scope.environment_kind = 'unowned_cwd' AND scope.cwd = prep.destination AND scope.worktree_path IS NULL
  AND job.staging_path = prep.destination AND job.staging_repo_root IS NULL AND job.staging_exact_oid IS NULL
  AND job.pin_exact_checkout_oid IS NULL AND job.pin_logical_base IS NULL AND job.pin_freshness IS NULL
  AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id) = 2
  AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations r WHERE r.request_id = capture.request_id OR (r.resource_identity = prep.destination AND r.status <> 'released'))
  AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts r WHERE r.request_id = capture.request_id)
  AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = capture.request_id OR a.resource_identity = prep.destination)
  AND NOT EXISTS (SELECT 1 FROM project_workspace_preparations w WHERE w.request_id = capture.request_id OR w.destination = prep.destination);


CREATE TRIGGER project_unowned_published_job_staging_immutable
BEFORE UPDATE OF staging_path, staging_repo_root, staging_exact_oid, pin_exact_checkout_oid, pin_logical_base, pin_freshness ON product_creation_jobs
WHEN OLD.status IN ('delivery_pending', 'published')
 AND EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = OLD.request_id AND p.git_policy = 'direct')
 AND (NEW.staging_path IS NOT OLD.staging_path OR NEW.staging_repo_root IS NOT OLD.staging_repo_root
      OR NEW.staging_exact_oid IS NOT OLD.staging_exact_oid OR NEW.pin_exact_checkout_oid IS NOT OLD.pin_exact_checkout_oid
      OR NEW.pin_logical_base IS NOT OLD.pin_logical_base OR NEW.pin_freshness IS NOT OLD.pin_freshness)
BEGIN
    SELECT RAISE(ABORT, 'unowned project member staging is immutable');
END;
