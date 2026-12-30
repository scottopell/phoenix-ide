ALTER TABLE managed_project_members ADD COLUMN delivery_claim_state TEXT NOT NULL DEFAULT 'unstarted'
    CHECK (delivery_claim_state IN ('unstarted', 'delivery', 'reconcile', 'ambiguous'));
UPDATE managed_project_members SET delivery_claim_state = 'delivery'
WHERE EXISTS (SELECT 1 FROM product_creation_jobs j
              WHERE j.request_id = managed_project_members.request_id
                AND j.status = 'delivery_pending'
                AND NOT (j.claim_token IS NULL AND j.delivery_retry_at_unix_micros IS NOT NULL));
