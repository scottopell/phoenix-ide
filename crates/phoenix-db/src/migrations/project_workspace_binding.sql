ALTER TABLE work_scopes ADD COLUMN project_mapping_request_id TEXT REFERENCES product_creation_projects(request_id) ON DELETE RESTRICT;
CREATE UNIQUE INDEX work_scope_project_mapping_request_unique ON work_scopes(project_mapping_request_id) WHERE project_mapping_request_id IS NOT NULL;

CREATE TRIGGER work_scope_project_mapping_immutable
BEFORE UPDATE OF project_mapping_request_id ON work_scopes
WHEN OLD.project_mapping_request_id IS NOT NULL AND NEW.project_mapping_request_id IS NOT OLD.project_mapping_request_id
BEGIN
    SELECT RAISE(ABORT, 'project workspace binding is immutable');
END;

CREATE TRIGGER project_workspace_preparation_bound_update
BEFORE UPDATE ON project_workspace_preparations
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = OLD.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project workspace is immutable');
END;
CREATE TRIGGER project_workspace_preparation_bound_delete
BEFORE DELETE ON project_workspace_preparations
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = OLD.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project workspace is immutable');
END;
CREATE TRIGGER project_workspace_root_bound_update
BEFORE UPDATE ON project_workspace_preparation_roots
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id IN (OLD.request_id, NEW.request_id))
BEGIN
    SELECT RAISE(ABORT, 'published project workspace roots are immutable');
END;
CREATE TRIGGER project_workspace_root_bound_delete
BEFORE DELETE ON project_workspace_preparation_roots
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = OLD.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project workspace roots are immutable');
END;
CREATE TRIGGER project_workspace_root_bound_insert
BEFORE INSERT ON project_workspace_preparation_roots
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = NEW.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project workspace roots are immutable');
END;

CREATE TRIGGER project_workspace_scope_path_immutable
BEFORE UPDATE OF cwd, worktree_path, environment_kind ON work_scopes
WHEN OLD.project_mapping_request_id IS NOT NULL AND
    (NEW.cwd IS NOT OLD.cwd OR NEW.worktree_path IS NOT OLD.worktree_path OR NEW.environment_kind IS NOT OLD.environment_kind)
BEGIN
    SELECT RAISE(ABORT, 'published project workspace path is immutable');
END;
CREATE TRIGGER project_capture_bound_update
BEFORE UPDATE ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id IN (OLD.request_id, NEW.request_id))
BEGIN
    SELECT RAISE(ABORT, 'published project capture is immutable');
END;
CREATE TRIGGER project_capture_bound_delete
BEFORE DELETE ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = OLD.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project capture is immutable');
END;
CREATE TRIGGER project_capture_bound_insert
BEFORE INSERT ON product_creation_project_roots
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = NEW.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project capture is immutable');
END;
CREATE TRIGGER project_start_bound_update
BEFORE UPDATE ON product_creation_project_root_starts
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id IN (OLD.request_id, NEW.request_id))
BEGIN
    SELECT RAISE(ABORT, 'published project root start is immutable');
END;
CREATE TRIGGER project_start_bound_delete
BEFORE DELETE ON product_creation_project_root_starts
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = OLD.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project root start is immutable');
END;
CREATE TRIGGER project_start_bound_insert
BEFORE INSERT ON product_creation_project_root_starts
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = NEW.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project root start is immutable');
END;
CREATE TRIGGER project_evidence_bound_update
BEFORE UPDATE ON product_creation_project_physical_evidence
WHEN EXISTS (SELECT 1 FROM project_workspace_preparations p JOIN work_scopes s ON s.project_mapping_request_id = p.request_id WHERE p.reservation_id = OLD.reservation_id)
BEGIN
    SELECT RAISE(ABORT, 'published project evidence is immutable');
END;
CREATE TRIGGER project_reservation_bound_update
BEFORE UPDATE ON product_creation_resource_reservations
WHEN EXISTS (SELECT 1 FROM project_workspace_preparations p JOIN work_scopes s ON s.project_mapping_request_id = p.request_id WHERE p.reservation_id = OLD.id)
 AND NOT (NEW.id IS OLD.id AND NEW.request_id IS OLD.request_id
          AND NEW.repository_identity IS OLD.repository_identity AND NEW.resource_identity IS OLD.resource_identity
          AND NEW.ownership_token IS OLD.ownership_token
          AND NEW.created_at_unix_micros IS OLD.created_at_unix_micros
          AND NEW.status = 'cleanup_required'
          AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id = OLD.request_id
                      AND ((OLD.status = 'present' AND j.status = 'cancelling')
                           OR (OLD.status = 'cleanup_required' AND j.status = 'deletion_pending'))
                      AND j.claim_generation = NEW.generation))
BEGIN
    SELECT RAISE(ABORT, 'published project reservation identity is immutable');
END;

CREATE VIEW valid_project_workspace_bindings AS
SELECT scope.id AS work_scope_id, capture.request_id, capture.project_id, prep.destination
FROM work_scopes scope
JOIN product_creation_projects capture ON capture.request_id = scope.project_mapping_request_id AND capture.git_policy = 'managed'
JOIN product_creation_jobs job ON job.request_id = capture.request_id AND job.status = 'delivery_pending'
    AND job.published_product_id = job.product_conversation_id
JOIN conversations member ON member.id = job.published_conversation_id
    AND member.product_conversation_id = job.published_product_id
    AND member.work_scope_id = scope.id AND member.runtime_role = 'user' AND member.archived = 1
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
  AND (SELECT count(*) FROM project_workspace_preparation_roots r WHERE r.request_id = capture.request_id) = 2;

CREATE TRIGGER project_workspace_binding_requires_complete_mapping
AFTER UPDATE OF project_mapping_request_id ON work_scopes
WHEN NEW.project_mapping_request_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM valid_project_workspace_bindings WHERE work_scope_id = NEW.id
)
BEGIN
    SELECT RAISE(ABORT, 'project workspace mapping is incomplete');
END;
CREATE TRIGGER project_workspace_binding_no_direct_insert
BEFORE INSERT ON work_scopes
WHEN NEW.project_mapping_request_id IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'project workspace binding requires complete mapping');
END;
CREATE TRIGGER project_workspace_member_binding_immutable
BEFORE UPDATE OF work_scope_id, product_conversation_id, runtime_role, parent_conversation_id, sub_agent_cwd_override, archived ON conversations
WHEN EXISTS (SELECT 1 FROM work_scopes s WHERE s.id = OLD.work_scope_id AND s.project_mapping_request_id IS NOT NULL)
 AND (NEW.work_scope_id IS NOT OLD.work_scope_id OR NEW.product_conversation_id IS NOT OLD.product_conversation_id
      OR NEW.runtime_role IS NOT OLD.runtime_role OR NEW.parent_conversation_id IS NOT OLD.parent_conversation_id
      OR NEW.sub_agent_cwd_override IS NOT OLD.sub_agent_cwd_override OR NEW.archived IS NOT OLD.archived)
BEGIN
    SELECT RAISE(ABORT, 'published project member binding is immutable');
END;
CREATE TRIGGER project_workspace_member_no_additional_insert
BEFORE INSERT ON conversations
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE id = NEW.work_scope_id AND project_mapping_request_id IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'staged project workspace does not admit additional members');
END;
CREATE TRIGGER project_workspace_member_no_additional_move
BEFORE UPDATE OF work_scope_id ON conversations
WHEN NEW.work_scope_id IS NOT OLD.work_scope_id AND EXISTS
    (SELECT 1 FROM work_scopes WHERE id = NEW.work_scope_id AND project_mapping_request_id IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'staged project workspace does not admit additional members');
END;
CREATE TRIGGER project_identity_bound_update
BEFORE UPDATE ON product_creation_projects
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = OLD.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project identity is immutable');
END;
CREATE TRIGGER project_identity_bound_delete
BEFORE DELETE ON product_creation_projects
WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = OLD.request_id)
BEGIN
    SELECT RAISE(ABORT, 'published project identity is immutable');
END;
