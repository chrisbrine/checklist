-- Only the authenticated request drives a review report; no background worker resumes one.
-- A job whose lease, or whose deferral, ended more than $1 seconds ago has lost its driver.
-- Settle it as a replayable interruption. A live driver holds its row locks, so SKIP LOCKED
-- leaves it alone, and the lease epoch change fences any later write by the old driver.
WITH orphaned AS (
    SELECT o.id, j.id AS job_id
    FROM checklist.operations o
    JOIN checklist.worker_jobs j ON j.kind = 'operation' AND j.target_id = o.id::text
        AND j.dedupe_key = j.target_id
    WHERE o.method = 'review_evidence_add' AND o.state IN ('queued','running')
        AND (j.state = 'leased' AND j.lease_until <= statement_timestamp() - $1 * interval '1 second'
            OR j.state = 'ready' AND j.lease_epoch > 0
                AND j.available_at <= statement_timestamp() - $1 * interval '1 second')
    FOR UPDATE OF o, j SKIP LOCKED
), settled AS (
    UPDATE checklist.operations o SET state = 'failed', revision = o.revision + 1,
        recoverable = (o.incarnation = i.incarnation),
        outcome_unknown = (o.outcome_unknown OR o.state = 'running'),
        interruption_code = 'OPERATION_INTERRUPTED', terminal_at = statement_timestamp(),
        interruption_replay_until = statement_timestamp() + interval '30 days'
    FROM orphaned, checklist.installation i
    WHERE o.id = orphaned.id AND i.singleton
    RETURNING orphaned.job_id
)
UPDATE checklist.worker_jobs j SET state = 'suspended', lease_owner = NULL, lease_until = NULL,
    lease_epoch = j.lease_epoch + 1, last_error_code = 'OPERATION_LEASE_EXPIRED'
FROM settled WHERE j.id = settled.job_id
