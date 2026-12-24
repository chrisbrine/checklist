SELECT project_id::text,
       triage_id::text,
       id::text,
       revision::bigint,
       ended_at IS NOT NULL,
       to_char(COALESCE(started_at, (details->>'last_checkpoint')::timestamptz, statement_timestamp()) AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
       to_char(GREATEST(COALESCE(ended_at, statement_timestamp()), COALESCE(started_at, statement_timestamp())) AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
FROM checklist.triage_orchestrations
WHERE project_id = ANY($1::text[])
  AND session_id = $2
ORDER BY started_at DESC NULLS LAST, id DESC
LIMIT 10
