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
  AND (SELECT count(*) FROM project_workspace_preparation_roots r WHERE r.request_id = capture.request_id) = 2;


CREATE TRIGGER project_workspace_publication_requires_delivery
BEFORE UPDATE OF status ON product_creation_jobs
WHEN NEW.status = 'published' AND OLD.status != 'published'
 AND EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = OLD.request_id)
 AND NOT COALESCE((
    OLD.status = 'delivery_pending' AND OLD.provisioning_stage = 'bootstrap_initial_turn'
    AND OLD.claim_worker_id IS NOT NULL AND OLD.claim_token IS NOT NULL
    AND OLD.claim_lease_until_unix_micros > NEW.stage_updated_at_unix_micros
    AND OLD.claim_lease_until_unix_micros > CAST(unixepoch('subsec') * 1000000 AS INTEGER)
    AND OLD.stage_updated_at_unix_micros <= NEW.stage_updated_at_unix_micros
    AND NEW.request_id IS OLD.request_id AND NEW.product_conversation_id IS OLD.product_conversation_id
    AND NEW.published_product_id IS OLD.published_product_id
    AND NEW.published_conversation_id IS OLD.published_conversation_id
    AND NEW.claim_generation IS OLD.claim_generation
    AND NEW.claim_worker_id IS NULL AND NEW.claim_token IS NULL
    AND NEW.claim_lease_until_unix_micros IS NULL AND NEW.delivery_retry_at_unix_micros IS NULL
    AND NEW.provisioning_stage = 'finalize_publication'
    AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b WHERE b.request_id = OLD.request_id)
    AND EXISTS (SELECT 1 FROM steering_acceptance_receipts r
        WHERE r.conversation_id = OLD.published_conversation_id AND r.message_id = OLD.request_id
          AND r.request_fingerprint = 'product-create:' || OLD.request_id)
 ), 0)
BEGIN
    SELECT RAISE(ABORT, 'project publication requires accepted delivery and live claim');
END;

CREATE TRIGGER project_workspace_publication_unarchives_member
AFTER UPDATE OF status ON product_creation_jobs
WHEN NEW.status = 'published' AND OLD.status != 'published'
 AND EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = NEW.request_id)
BEGIN
    UPDATE conversations SET archived = 0 WHERE id = NEW.published_conversation_id AND archived = 1;
    SELECT RAISE(ABORT, 'project publication requires exact unarchived binding')
      WHERE NOT EXISTS (SELECT 1 FROM valid_project_workspace_bindings b
          JOIN conversations c ON c.work_scope_id = b.work_scope_id
          WHERE b.request_id = NEW.request_id AND c.id = NEW.published_conversation_id AND c.archived = 0);
END;

CREATE TRIGGER project_workspace_published_job_identity_immutable
BEFORE UPDATE OF request_id, product_conversation_id, published_product_id, published_conversation_id ON product_creation_jobs
WHEN EXISTS (SELECT 1 FROM work_scopes s WHERE s.project_mapping_request_id = OLD.request_id)
 AND (NEW.request_id IS NOT OLD.request_id OR NEW.product_conversation_id IS NOT OLD.product_conversation_id
      OR NEW.published_product_id IS NOT OLD.published_product_id
      OR NEW.published_conversation_id IS NOT OLD.published_conversation_id)
 AND NOT COALESCE((
    OLD.status = 'delivery_pending' AND NEW.status = 'cancelling'
    AND OLD.objective_origin <> 'federated_conversation'
    AND NEW.request_id IS OLD.request_id AND NEW.product_conversation_id IS OLD.product_conversation_id
    AND NEW.published_product_id IS NULL AND NEW.published_conversation_id IS NULL
    AND NEW.claim_generation = OLD.claim_generation + 1
    AND NEW.claim_worker_id IS NULL AND NEW.claim_token IS NULL AND NEW.claim_lease_until_unix_micros IS NULL
    AND NEW.retry_at_unix_micros IS NULL
    AND NEW.cleanup_worker_id IS NULL AND NEW.cleanup_token IS NULL AND NEW.cleanup_lease_until_unix_micros IS NULL
    AND NEW.last_error IS NULL AND NEW.cancelled_at_unix_micros IS NULL
    AND NEW.deletion_requested_at_unix_micros IS NULL
    AND EXISTS (
        SELECT 1 FROM conversations c
        JOIN product_conversations p ON p.id = c.product_conversation_id
        WHERE c.id = OLD.published_conversation_id
          AND p.id = OLD.product_conversation_id AND p.id = OLD.published_product_id
          AND p.kind = 'ordinary' AND p.ordinary_lifecycle = 'open'
          AND c.archived = 1 AND c.runtime_role = 'user' AND c.parent_conversation_id IS NULL
          AND NOT EXISTS (SELECT 1 FROM conversations other
                          WHERE other.product_conversation_id = p.id AND other.id <> c.id)
          AND NOT EXISTS (SELECT 1 FROM steering_acceptance_receipts receipt
                          WHERE receipt.conversation_id = c.id)
    )
 ), 0)
BEGIN
    SELECT RAISE(ABORT, 'project member job identity is immutable');
END;

DROP TRIGGER project_workspace_member_binding_immutable;
CREATE TRIGGER project_workspace_member_binding_immutable
BEFORE UPDATE OF work_scope_id, product_conversation_id, runtime_role, parent_conversation_id, sub_agent_cwd_override, archived ON conversations
WHEN EXISTS (SELECT 1 FROM work_scopes s WHERE s.id = OLD.work_scope_id AND s.project_mapping_request_id IS NOT NULL)
 AND (NEW.work_scope_id IS NOT OLD.work_scope_id OR NEW.product_conversation_id IS NOT OLD.product_conversation_id
      OR NEW.runtime_role IS NOT OLD.runtime_role OR NEW.parent_conversation_id IS NOT OLD.parent_conversation_id
      OR NEW.sub_agent_cwd_override IS NOT OLD.sub_agent_cwd_override
      OR (NEW.archived IS NOT OLD.archived AND NOT (
          EXISTS (
              SELECT 1 FROM work_scopes s JOIN product_creation_jobs j ON j.request_id = s.project_mapping_request_id
              JOIN product_conversations p ON p.id = j.published_product_id
              WHERE s.id = OLD.work_scope_id AND j.published_conversation_id = OLD.id
                AND j.published_product_id = OLD.product_conversation_id AND j.status = 'published'
                AND ((OLD.archived = 1 AND NEW.archived = 0 AND p.ordinary_lifecycle = 'open')
                  OR (OLD.archived = 0 AND NEW.archived = 1))
          )
      )))
BEGIN
    SELECT RAISE(ABORT, 'published project member binding is immutable');
END;
