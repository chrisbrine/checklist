SELECT e.seq
FROM checklist.events e
WHERE e.project_id = $1
  AND e.entity_id = $2
  AND e.occurred_at >= $3::timestamptz - interval '5 seconds'
  AND e.occurred_at <= $3::timestamptz + interval '60 seconds'
ORDER BY e.seq ASC
LIMIT 1
