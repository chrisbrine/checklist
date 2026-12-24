SELECT project_id::text, triage_id::text, id::text,
       to_char((details->>'last_checkpoint')::timestamptz AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
FROM checklist.triage_orchestrations
WHERE project_id = ANY($1::text[])
  AND session_id = $2
  AND ended_at IS NULL
  AND details->>'last_checkpoint' IS NOT NULL
ORDER BY (details->>'last_checkpoint')::timestamptz DESC, id DESC
LIMIT 5
