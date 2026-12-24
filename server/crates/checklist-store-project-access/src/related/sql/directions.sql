SELECT m.id::text,
       m.task_id::text,
       m.kind,
       m.origin,
       left(m.body, 500) AS body,
       length(m.body) > 500 AS body_truncated,
       to_char(m.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS created_at,
       to_char((m.created_at - interval '1 hour') AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS win_lo,
       to_char((m.created_at + interval '1 hour') AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS win_hi
FROM checklist.messages m
WHERE m.project_id = $1::text
  AND m.task_id = ANY($2::text[])
  AND m.conversation_id IS NULL
  AND m.origin = 'owner_verified'
  AND m.details->'retracted' IS DISTINCT FROM 'true'::jsonb
  AND NOT COALESCE(m.details->'canonical_record_invalid' = 'true'::jsonb, false)
ORDER BY m.created_at DESC, m.id DESC
LIMIT 100
