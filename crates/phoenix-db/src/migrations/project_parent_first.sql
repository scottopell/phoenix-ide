CREATE TABLE project_parent_first_preparations (
    request_id TEXT PRIMARY KEY REFERENCES product_creation_projects(request_id) ON DELETE RESTRICT,
    destination TEXT NOT NULL UNIQUE CHECK(length(trim(destination)) > 0),
    parent_identity TEXT NOT NULL CHECK(length(parent_identity) > 0),
    directory_identity TEXT CHECK(directory_identity IS NULL OR length(directory_identity) > 0),
    shared_link_attempted INTEGER NOT NULL DEFAULT 0 CHECK(shared_link_attempted IN (0, 1)),
    shared_link_identity TEXT CHECK(shared_link_identity IS NULL OR length(shared_link_identity) > 0),
    generation INTEGER NOT NULL,
    worker_id TEXT NOT NULL,
    claim_token TEXT NOT NULL,
    CHECK(shared_link_identity IS NULL OR (directory_identity IS NOT NULL AND shared_link_attempted = 1))
);
CREATE TRIGGER project_parent_first_identity_immutable
BEFORE UPDATE ON project_parent_first_preparations
WHEN NEW.request_id IS NOT OLD.request_id OR NEW.destination IS NOT OLD.destination
 OR NEW.parent_identity IS NOT OLD.parent_identity
 OR (OLD.directory_identity IS NOT NULL AND NEW.directory_identity IS NOT OLD.directory_identity)
 OR NEW.shared_link_attempted < OLD.shared_link_attempted
 OR (OLD.shared_link_identity IS NOT NULL AND NEW.shared_link_identity IS NOT OLD.shared_link_identity)
 OR EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'parent-first workspace identity is immutable'); END;
CREATE TRIGGER project_parent_first_no_delete
BEFORE DELETE ON project_parent_first_preparations
BEGIN SELECT RAISE(ABORT, 'parent-first workspace custody must be retained'); END;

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
JOIN project_parent_first_preparations prep ON prep.request_id = capture.request_id AND prep.directory_identity IS NOT NULL AND prep.shared_link_identity IS NOT NULL
JOIN product_creation_project_root_starts start ON start.request_id = capture.request_id AND start.ordinal = 0
JOIN product_creation_resource_reservations reservation ON reservation.id = start.reservation_id AND reservation.request_id = capture.request_id AND reservation.status = 'present'
JOIN product_creation_project_physical_evidence evidence ON evidence.reservation_id = start.reservation_id
JOIN product_creation_project_roots managed ON managed.request_id = capture.request_id AND managed.ordinal = 0 AND managed.kind = 'git_checkout'
JOIN product_creation_project_roots shared ON shared.request_id = capture.request_id AND shared.ordinal = 1 AND shared.kind = 'directory'
WHERE scope.environment_kind = 'unowned_cwd' AND scope.cwd = prep.destination AND scope.worktree_path IS NULL
  AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id = capture.request_id) = 2
  AND reservation.resource_identity = prep.destination || '/0-managed'
  AND prep.destination NOT IN (SELECT destination FROM project_workspace_preparations);
CREATE TRIGGER parent_first_exclusive_representation
BEFORE INSERT ON project_parent_first_preparations
WHEN EXISTS (SELECT 1 FROM project_workspace_preparations WHERE request_id=NEW.request_id OR destination=NEW.destination)
  OR EXISTS (SELECT 1 FROM project_unowned_preparations WHERE request_id=NEW.request_id OR destination=NEW.destination)
BEGIN SELECT RAISE(ABORT, 'parent-first workspace conflicts with existing preparation'); END;
CREATE TRIGGER parent_first_prevents_composed_representation
BEFORE INSERT ON project_workspace_preparations
WHEN EXISTS (SELECT 1 FROM project_parent_first_preparations WHERE request_id=NEW.request_id OR destination=NEW.destination)
BEGIN SELECT RAISE(ABORT, 'workspace conflicts with parent-first preparation'); END;
CREATE TRIGGER parent_first_prevents_unowned_representation
BEFORE INSERT ON project_unowned_preparations
WHEN EXISTS (SELECT 1 FROM project_parent_first_preparations WHERE request_id=NEW.request_id OR destination=NEW.destination)
BEGIN SELECT RAISE(ABORT, 'workspace conflicts with parent-first preparation'); END;

CREATE TRIGGER parent_first_bound_evidence_update
BEFORE UPDATE ON product_creation_project_physical_evidence
WHEN EXISTS (SELECT 1 FROM product_creation_project_root_starts s JOIN project_parent_first_preparations p ON p.request_id=s.request_id JOIN work_scopes w ON w.project_mapping_request_id=p.request_id WHERE s.reservation_id=OLD.reservation_id)
BEGIN SELECT RAISE(ABORT, 'published parent-first project evidence is immutable'); END;
CREATE TRIGGER parent_first_bound_evidence_delete
BEFORE DELETE ON product_creation_project_physical_evidence
WHEN EXISTS (SELECT 1 FROM product_creation_project_root_starts s JOIN project_parent_first_preparations p ON p.request_id=s.request_id JOIN work_scopes w ON w.project_mapping_request_id=p.request_id WHERE s.reservation_id=OLD.reservation_id)
BEGIN SELECT RAISE(ABORT, 'published parent-first project evidence is immutable'); END;
CREATE TRIGGER parent_first_bound_reservation_update
BEFORE UPDATE ON product_creation_resource_reservations
WHEN EXISTS (SELECT 1 FROM project_parent_first_preparations p JOIN product_creation_project_root_starts s ON s.request_id=p.request_id AND s.ordinal=0 JOIN work_scopes w ON w.project_mapping_request_id=p.request_id WHERE s.reservation_id=OLD.id)
 AND NOT (NEW.id IS OLD.id AND NEW.request_id IS OLD.request_id
          AND NEW.repository_identity IS OLD.repository_identity AND NEW.resource_identity IS OLD.resource_identity
          AND NEW.ownership_token IS OLD.ownership_token AND NEW.created_at_unix_micros IS OLD.created_at_unix_micros
          AND NEW.status = 'cleanup_required'
          AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id=OLD.request_id
                      AND ((OLD.status='present' AND j.status='cancelling') OR (OLD.status='cleanup_required' AND j.status='deletion_pending'))
                      AND j.claim_generation=NEW.generation))
BEGIN SELECT RAISE(ABORT, 'published parent-first project reservation is immutable'); END;
CREATE TRIGGER parent_first_bound_reservation_delete
BEFORE DELETE ON product_creation_resource_reservations
WHEN EXISTS (SELECT 1 FROM project_parent_first_preparations p JOIN work_scopes w ON w.project_mapping_request_id=p.request_id WHERE p.request_id=OLD.request_id)
BEGIN SELECT RAISE(ABORT, 'published parent-first project reservation is immutable'); END;
