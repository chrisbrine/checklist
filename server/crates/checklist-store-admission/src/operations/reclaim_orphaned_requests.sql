-- Only the authenticated request drives these operations; no background worker resumes one.
-- Reports and batch verdicts lease their job right after admission: the driver has stopped
-- when the lease, the deferral or the unleased admission ended more than $1 seconds ago.
-- Upload commits never lease their job; each drive stamps available_at when it starts and
-- renews it while its storage work runs (CL-784): the driver has stopped when its job was
-- last started or renewed more than $2 seconds ago. Settle each as a replayable
-- interruption. A live driver holds its row locks, so SKIP LOCKED leaves it alone, and the
-- lease epoch change fences any later write by the old driver.
WITH orphaned AS (
    SELECT o.id, j.id AS job_id
    FROM checklist.operations o
    JOIN checklist.worker_jobs j ON j.kind = 'operation'
        AND o.id = CASE WHEN pg_input_is_valid(j.target_id, 'uuid') THEN j.target_id::uuid END
        AND j.target_id = o.id::text AND j.dedupe_key = j.target_id
    WHERE o.state IN ('queued','running') AND (
        o.method IN ('review_evidence_add','batch_review_record') AND (
            j.state = 'leased' AND j.lease_until <= statement_timestamp() - $1 * interval '1 second'
            OR j.state = 'ready' AND j.available_at <= statement_timestamp() - $1 * interval '1 second')
        OR o.method IN ('attachment_add','upload_commit') AND j.state = 'ready'
            AND j.available_at <= statement_timestamp() - $2 * interval '1 second')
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
