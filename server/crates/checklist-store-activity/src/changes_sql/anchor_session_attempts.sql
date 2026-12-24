SELECT project_id::text, id::text
FROM checklist.attempts
WHERE session_id = $1
  AND project_id = ANY($2::text[])
ORDER BY started_at DESC NULLS LAST, id DESC
LIMIT 50
