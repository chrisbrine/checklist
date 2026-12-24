SELECT f.id::text,
       f.task_id::text,
       f.gate,
       f.severity,
       COALESCE(f.details->>'description', f.details->>'summary', f.details->>'title', f.details->>'message', '') AS body
FROM checklist.findings f
WHERE f.project_id = $1::text
  AND f.task_id = ANY($2::text[])
  AND f.state = 'open'
ORDER BY f.created_at ASC, f.id ASC
LIMIT 150
