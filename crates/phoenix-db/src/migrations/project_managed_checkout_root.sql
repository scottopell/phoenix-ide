ALTER TABLE project_parent_first_preparations
    ADD COLUMN checkout_is_root INTEGER NOT NULL DEFAULT 0 CHECK (checkout_is_root IN (0, 1));

ALTER TABLE project_parent_first_preparations
    ADD COLUMN custody_identity TEXT CHECK (custody_identity IS NULL OR
        (checkout_is_root = 1 AND length(trim(custody_identity)) > 0 AND custody_identity IS NOT directory_identity));

CREATE TRIGGER project_parent_first_custody_immutable
BEFORE UPDATE OF custody_identity ON project_parent_first_preparations
WHEN OLD.custody_identity IS NOT NULL AND NEW.custody_identity IS NOT OLD.custody_identity
BEGIN
    SELECT RAISE(ABORT, 'managed checkout custody is immutable');
END;

CREATE TRIGGER project_parent_first_checkout_layout_immutable
BEFORE UPDATE OF checkout_is_root ON project_parent_first_preparations
WHEN NEW.checkout_is_root IS NOT OLD.checkout_is_root
BEGIN
    SELECT RAISE(ABORT, 'managed workspace layout is immutable');
END;

DROP VIEW valid_project_workspace_custody;
CREATE VIEW valid_project_workspace_custody AS
SELECT scope.id AS work_scope_id, capture.request_id, capture.project_id, prep.destination
FROM work_scopes scope
JOIN product_creation_projects capture ON capture.request_id = scope.project_mapping_request_id AND capture.git_policy = 'managed'
JOIN project_parent_first_preparations prep ON prep.request_id = capture.request_id AND prep.directory_identity IS NOT NULL AND ((capture.expected_root_count IS NOT 1 AND prep.shared_link_identity IS NOT NULL) OR (capture.expected_root_count = 1 AND prep.shared_link_attempted = 0 AND prep.shared_link_identity IS NULL))
WHERE scope.environment_kind = 'unowned_cwd' AND scope.cwd = prep.destination AND scope.worktree_path IS NULL
  AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id) = COALESCE(capture.expected_root_count, 2)
  AND (SELECT min(ordinal) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id) = 0
  AND (SELECT max(ordinal) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id) = COALESCE(capture.expected_root_count, 2) - 1
  AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.kind = 'directory') = CASE WHEN capture.expected_root_count = 1 THEN 0 ELSE 1 END
  AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.kind = 'directory' AND r.directory_identity IS NOT NULL AND length(trim(r.directory_identity)) > 0) = CASE WHEN capture.expected_root_count = 1 THEN 0 ELSE 1 END
  AND EXISTS (SELECT 1 FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.kind = 'git_checkout')
  AND NOT EXISTS (SELECT 1 FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.kind NOT IN ('git_checkout', 'directory'))
  AND (capture.expected_root_count IS NOT NULL OR (EXISTS (SELECT 1 FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.ordinal = 0 AND r.kind = 'git_checkout') AND EXISTS (SELECT 1 FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.ordinal = 1 AND r.kind = 'directory')))
  AND NOT EXISTS (
      SELECT 1 FROM product_creation_project_roots r
      WHERE r.request_id = capture.request_id AND r.kind = 'git_checkout'
        AND ((capture.expected_root_count IS NOT NULL AND (coalesce(length(trim(r.checkout_identity)), 0) = 0
          OR coalesce(length(trim(r.git_dir_identity)), 0) = 0
          OR coalesce(length(trim(r.common_dir_identity)), 0) = 0))
          OR NOT EXISTS (
            SELECT 1 FROM product_creation_project_root_starts st
            JOIN product_creation_resource_reservations q ON q.id = st.reservation_id AND q.request_id = r.request_id AND q.status IN ('present', 'cleanup_required')
            JOIN product_creation_project_physical_evidence e ON e.reservation_id = q.id
            WHERE st.request_id = r.request_id AND st.ordinal = r.ordinal
              AND q.repository_identity = r.resolved_path
              AND ((prep.checkout_is_root = 0 AND q.resource_identity = prep.destination || '/' || r.ordinal || '-managed')
                OR (prep.checkout_is_root = 1 AND capture.expected_root_count = 1 AND r.ordinal = 0 AND prep.custody_identity IS NOT NULL
                  AND q.resource_identity = prep.destination AND e.checkout_identity = prep.directory_identity))
              AND e.common_identity = r.common_dir_identity
              AND length(trim(e.checkout_identity)) > 0 AND length(trim(e.registration_identity)) > 0
        ))
  )
  AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts st LEFT JOIN product_creation_project_roots r ON r.request_id = st.request_id AND r.ordinal = st.ordinal AND r.kind = 'git_checkout' WHERE st.request_id = capture.request_id AND r.ordinal IS NULL)
  AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations q LEFT JOIN product_creation_project_root_starts st ON st.reservation_id = q.id AND st.request_id = q.request_id WHERE q.request_id = capture.request_id AND st.reservation_id IS NULL)
  AND prep.destination NOT IN (SELECT destination FROM project_workspace_preparations);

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
  AND NOT EXISTS (SELECT 1 FROM project_workspace_preparations w WHERE w.request_id = capture.request_id OR w.destination = prep.destination)
UNION ALL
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
JOIN project_parent_first_preparations prep ON prep.request_id = capture.request_id AND prep.directory_identity IS NOT NULL AND ((capture.expected_root_count IS NOT 1 AND prep.shared_link_identity IS NOT NULL) OR (capture.expected_root_count = 1 AND prep.shared_link_attempted = 0 AND prep.shared_link_identity IS NULL))
WHERE scope.environment_kind = 'unowned_cwd' AND scope.cwd = prep.destination AND scope.worktree_path IS NULL
  AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id) = COALESCE(capture.expected_root_count, 2)
  AND (SELECT min(ordinal) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id) = 0
  AND (SELECT max(ordinal) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id) = COALESCE(capture.expected_root_count, 2) - 1
  AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.kind = 'directory') = CASE WHEN capture.expected_root_count = 1 THEN 0 ELSE 1 END
  AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.kind = 'directory' AND r.directory_identity IS NOT NULL AND length(trim(r.directory_identity)) > 0) = CASE WHEN capture.expected_root_count = 1 THEN 0 ELSE 1 END
  AND EXISTS (SELECT 1 FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.kind = 'git_checkout')
  AND NOT EXISTS (SELECT 1 FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.kind NOT IN ('git_checkout', 'directory'))
  AND (capture.expected_root_count IS NOT NULL OR (EXISTS (SELECT 1 FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.ordinal = 0 AND r.kind = 'git_checkout') AND EXISTS (SELECT 1 FROM product_creation_project_roots r WHERE r.request_id = capture.request_id AND r.ordinal = 1 AND r.kind = 'directory')))
  AND NOT EXISTS (
      SELECT 1 FROM product_creation_project_roots r
      WHERE r.request_id = capture.request_id AND r.kind = 'git_checkout'
        AND ((capture.expected_root_count IS NOT NULL AND (coalesce(length(trim(r.checkout_identity)), 0) = 0
          OR coalesce(length(trim(r.git_dir_identity)), 0) = 0
          OR coalesce(length(trim(r.common_dir_identity)), 0) = 0))
          OR NOT EXISTS (
            SELECT 1 FROM product_creation_project_root_starts st
            JOIN product_creation_resource_reservations q ON q.id = st.reservation_id AND q.request_id = r.request_id AND q.status = 'present'
            JOIN product_creation_project_physical_evidence e ON e.reservation_id = q.id
            WHERE st.request_id = r.request_id AND st.ordinal = r.ordinal
              AND q.repository_identity = r.resolved_path
              AND ((prep.checkout_is_root = 0 AND q.resource_identity = prep.destination || '/' || r.ordinal || '-managed')
                OR (prep.checkout_is_root = 1 AND capture.expected_root_count = 1 AND r.ordinal = 0 AND prep.custody_identity IS NOT NULL
                  AND q.resource_identity = prep.destination AND e.checkout_identity = prep.directory_identity))
              AND e.common_identity = r.common_dir_identity
              AND length(trim(e.checkout_identity)) > 0 AND length(trim(e.registration_identity)) > 0
        ))
  )
  AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts st LEFT JOIN product_creation_project_roots r ON r.request_id = st.request_id AND r.ordinal = st.ordinal AND r.kind = 'git_checkout' WHERE st.request_id = capture.request_id AND r.ordinal IS NULL)
  AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations q LEFT JOIN product_creation_project_root_starts st ON st.reservation_id = q.id AND st.request_id = q.request_id WHERE q.request_id = capture.request_id AND st.reservation_id IS NULL)
  AND prep.destination NOT IN (SELECT destination FROM project_workspace_preparations)
UNION ALL
SELECT scope.id, capture.request_id, capture.project_id, prep.destination
FROM work_scopes scope
JOIN product_creation_projects capture ON capture.request_id=scope.project_mapping_request_id AND capture.git_policy='direct'
JOIN managed_project_members membership ON membership.request_id=capture.request_id
JOIN product_creation_jobs job ON job.request_id=capture.request_id AND job.status IN ('delivery_pending','published') AND job.published_product_id=job.product_conversation_id
JOIN conversations member ON member.id=job.published_conversation_id AND member.product_conversation_id=job.published_product_id AND member.work_scope_id=scope.id AND member.runtime_role='user' AND ((job.status='delivery_pending' AND member.archived=1) OR job.status='published') AND member.parent_conversation_id IS NULL AND member.sub_agent_cwd_override IS NULL AND NOT EXISTS (SELECT 1 FROM conversations other WHERE other.work_scope_id=scope.id AND other.id<>member.id)
JOIN project_supplied_preparations prep ON prep.request_id=capture.request_id
WHERE scope.environment_kind='unowned_cwd' AND scope.cwd=prep.destination AND scope.worktree_path IS NULL
 AND job.staging_path=prep.destination AND job.staging_repo_root IS NULL AND job.staging_exact_oid IS NULL AND job.pin_exact_checkout_oid IS NULL AND job.pin_logical_base IS NULL AND job.pin_freshness IS NULL
 AND ((capture.expected_root_count=1 AND prep.parent_identity IS NULL AND prep.directory_identity IS NULL AND prep.custody_destination IS NOT NULL AND prep.custody_identity IS NOT NULL AND prep.destination=(SELECT resolved_path FROM product_creation_project_roots WHERE request_id=capture.request_id AND ordinal=0 AND kind='git_checkout') AND NOT EXISTS (SELECT 1 FROM project_supplied_links l WHERE l.request_id=capture.request_id))
 OR (capture.expected_root_count=3 AND prep.parent_identity IS NOT NULL AND prep.directory_identity IS NOT NULL AND (SELECT count(*) FROM project_supplied_links l WHERE l.request_id=capture.request_id)=3))
 AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id=capture.request_id)=capture.expected_root_count
 AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations r WHERE r.request_id=capture.request_id OR (r.resource_identity=prep.destination AND r.status<>'released'))
 AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts r WHERE r.request_id=capture.request_id)
 AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id=capture.request_id OR a.resource_identity=prep.destination)
 AND NOT EXISTS (SELECT 1 FROM project_workspace_preparations w WHERE w.request_id=capture.request_id OR w.destination=prep.destination);
