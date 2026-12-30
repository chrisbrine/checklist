-- Complete the open worker jobs of operations a semantic-commit repair settled. lib.rs appends
-- `AND o.id = $1` for one operation. The open jobs come from worker_jobs_open_idx; each target is
-- probed as a uuid and kept only when it is the operation ID's exact text, as before.
UPDATE checklist.worker_jobs j
SET state = 'complete', lease_owner = NULL, lease_until = NULL, lease_epoch = j.lease_epoch + 1
FROM checklist.operations o
JOIN checklist.operation_semantic_commits proof ON proof.operation_id = o.id
WHERE j.kind = 'operation' AND j.state <> 'complete'
  AND o.id = CASE WHEN pg_input_is_valid(j.target_id, 'uuid')
      AND j.target_id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
      THEN j.target_id::uuid END
  AND j.dedupe_key = j.target_id
  AND o.state = 'succeeded'
