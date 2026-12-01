UPDATE fork_proposals
SET status = 'dismissed',
    resolved_at = strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')
WHERE status = 'pending';
