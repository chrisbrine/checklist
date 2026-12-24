SELECT e.seq,
       to_char(e.occurred_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
       COALESCE(e.payload->>'orchestration_id', $3)
FROM checklist.events e
WHERE e.project_id = $1
  AND e.entity_id = $2
  AND e.kind = 'triage_orchestration_checkpoint'
  AND (e.payload->>'orchestration_id' IS NULL OR e.payload->>'orchestration_id' = $3)
  AND e.occurred_at >= $4::timestamptz - interval '5 seconds'
  AND e.occurred_at <= $5::timestamptz + interval '5 seconds'
ORDER BY e.seq DESC
LIMIT 1
