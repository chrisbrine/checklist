SELECT id::text,
       to_char((details->>'last_checkpoint')::timestamptz AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
FROM checklist.triage_orchestrations
WHERE project_id = $1
  AND triage_id = $2
  AND details->>'last_checkpoint' IS NOT NULL
ORDER BY (ended_at IS NULL) DESC, (details->>'last_checkpoint')::timestamptz DESC, id DESC
LIMIT 5
