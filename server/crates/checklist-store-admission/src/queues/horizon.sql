-- When the open unassigned jobs of the kinds $1 can next be claimed: a ready job at its
-- availability, a leased job when its lease ends. Operation jobs carry their method so the
-- worker routes them to its own lane. Only reads; the claim itself still decides.
SELECT j.kind::text AS kind, o.method,
       GREATEST(EXTRACT(EPOCH FROM min(CASE WHEN j.state = 'leased' THEN j.lease_until
                                            ELSE j.available_at END)
                                   - statement_timestamp()), 0)::float8 AS wait_seconds
FROM checklist.worker_jobs j
LEFT JOIN checklist.operations o ON j.kind = 'operation'
    AND o.id = CASE WHEN pg_input_is_valid(j.target_id, 'uuid') THEN j.target_id::uuid END
WHERE j.kind = ANY($1) AND j.machine_id IS NULL
    AND (j.state = 'ready' OR j.state = 'leased')
GROUP BY j.kind, o.method
