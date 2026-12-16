-- One active operation of method $2 in incarnation $1 whose worker job is suspended with
-- exhausted attempts ($3) and holds no lease. operations_active_idx yields the active operations
-- in admission order; each job is probed by its exact target text, and a job reaches its
-- operation through the primary key, as a uuid.
SELECT o.id
FROM checklist.operations o
JOIN checklist.worker_jobs j ON j.kind = 'operation'
  AND o.id = CASE WHEN pg_input_is_valid(j.target_id, 'uuid') THEN j.target_id::uuid END
  AND j.target_id = o.id::text AND j.dedupe_key = j.target_id
WHERE o.incarnation = $1 AND o.method = $2 AND o.state IN ('queued', 'running')
  AND j.state = 'suspended' AND j.last_error_code = $3
  AND j.lease_owner IS NULL AND j.lease_until IS NULL
ORDER BY o.created_at, o.id
LIMIT 1
