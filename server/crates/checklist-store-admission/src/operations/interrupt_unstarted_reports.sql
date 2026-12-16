-- The previous HTTP caller is drained. Reports require its authenticated input.
-- Only an original admission whose worker has never held a lease is known unstarted.
WITH unstarted AS (
    SELECT o.id, j.id AS job_id
    FROM checklist.operations o
    JOIN checklist.commands c USING (principal, command_id)
    JOIN checklist.worker_jobs j ON j.kind = 'operation'
        AND o.id = CASE WHEN pg_input_is_valid(j.target_id, 'uuid') THEN j.target_id::uuid END
        AND j.target_id = o.id::text AND j.dedupe_key = j.target_id AND j.project_id = o.project_id
    JOIN checklist.installation i ON i.singleton AND i.incarnation = o.incarnation
    WHERE o.method = 'review_evidence_add' AND o.state = 'queued' AND o.revision = 1
        AND o.started_at IS NULL AND NOT o.outcome_unknown AND NOT o.recoverable
        AND c.method = o.method AND c.project_id = o.project_id AND c.incarnation = o.incarnation
        AND c.state = 'accepted' AND NOT c.semantic_committed
        AND j.state = 'ready' AND j.attempt_count = 0 AND j.lease_epoch = 0
        AND j.lease_owner IS NULL AND j.lease_until IS NULL
    FOR UPDATE OF o, j
), interrupted AS (
    UPDATE checklist.operations o SET state = 'failed', revision = o.revision + 1,
        recoverable = true, interruption_code = 'OPERATION_INTERRUPTED',
        terminal_at = statement_timestamp(), interruption_replay_until = statement_timestamp() + interval '30 days'
    FROM unstarted u WHERE o.id = u.id
    RETURNING u.job_id
)
UPDATE checklist.worker_jobs j SET state = 'suspended', last_error_code = 'OPERATION_INTERRUPTED'
FROM interrupted WHERE j.id = interrupted.job_id
