-- Lease due jobs of one worker lane: $1 kind, $2 machine, $3 limit, $4 owner,
-- $5 attempt limit, $6 operation methods (NULL: any job), $7 exact operation.
WITH due AS (
  SELECT id FROM checklist.worker_jobs
  WHERE kind = $1 AND machine_id IS NOT DISTINCT FROM $2
    AND ($7::uuid IS NULL OR target_id=$7::uuid::text)
    AND ($6::text[] IS NULL OR EXISTS (
      -- Probe the primary key only for exact canonical lowercase hyphenated UUIDs;
      -- a non-UUID target matches no operation and raises no error.
      SELECT FROM checklist.operations o
      WHERE o.id=CASE WHEN worker_jobs.target_id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                      THEN worker_jobs.target_id::uuid END
        AND o.method=ANY($6)
        AND (o.method<>'media_round_delete' OR NOT EXISTS (
           SELECT FROM checklist.operations h WHERE h.project_id=o.project_id
             AND h.method='media_round_delete' AND h.state IN ('queued','running')
             AND (h.created_at,h.id)<(o.created_at,o.id)
        ))
    ))
    AND (state = 'ready' AND available_at <= statement_timestamp()
      OR state = 'leased' AND lease_until <= statement_timestamp())
  ORDER BY CASE WHEN state = 'leased' THEN lease_until ELSE available_at END, id
  LIMIT $3 FOR UPDATE SKIP LOCKED
)
UPDATE checklist.worker_jobs j
SET state = CASE WHEN attempt_count >= $5 THEN 'suspended' ELSE 'leased' END,
    last_error_code = CASE WHEN attempt_count >= $5 THEN 'WORKER_ATTEMPTS_EXHAUSTED'
                           ELSE last_error_code END,
    lease_owner = CASE WHEN attempt_count >= $5 THEN NULL ELSE $4::uuid END,
    lease_until = CASE WHEN attempt_count >= $5 THEN NULL
                       ELSE clock_timestamp() + interval '30 seconds' END,
    lease_epoch = lease_epoch + 1, attempt_count = LEAST(attempt_count + 1, $5)
FROM due WHERE j.id = due.id
RETURNING j.id, lease_epoch, lease_until, target_id::text, j.project_id::text
