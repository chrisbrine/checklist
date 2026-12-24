SELECT e.seq
FROM checklist.events e
WHERE e.project_id = $1
  AND e.entity_id = $2
  AND e.kind = 'work_checkpoint'
  AND e.payload->>'checkpoint_id' = $3
  AND e.occurred_at >= $4::timestamptz - interval '5 seconds'
  AND e.occurred_at <= $4::timestamptz + interval '300 seconds'
ORDER BY e.seq DESC
LIMIT 1
