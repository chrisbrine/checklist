-- Fetch one bounded batch inside a single monthly partition window [start_at, end_at)
-- using events_project_activity_idx (forward DESC or backward ASC index scan).
-- $1 projects, $2 start_at, $3 end_at, $4 batch_limit.
SELECT raw.id::text AS id,
       raw.project_id::text AS project_id,
       to_jsonb(raw.occurred_at) #>> '{}' AS created_at,
       raw.occurred_at::text AS cursor_at,
       raw.seq::bigint AS seq,
       raw.visibility,
       t.id::text AS task_id,
       (t.id IS NOT NULL
        AND raw.occurred_at >= COALESCE(t.created_at, '-infinity'::timestamptz)) AS browser_visible,
       left(raw.kind, 128) AS kind,
       CASE WHEN jsonb_typeof(raw.payload->'reason') = 'string'
            THEN NULLIF(left(raw.payload->>'reason', 256), '') END AS reason
FROM (
    SELECT e.id, e.project_id, e.occurred_at, e.seq, e.entity_kind, e.entity_id,
           e.visibility, e.kind, e.payload
    FROM unnest($1::text[]) AS allowed(project_id)
    CROSS JOIN LATERAL (
        SELECT ev.id, ev.project_id, ev.occurred_at, ev.seq,
               ev.entity_kind, ev.entity_id, ev.visibility, ev.kind, ev.payload
        FROM checklist.events ev
        WHERE ev.project_id = allowed.project_id
          AND ev.project_id IS NOT NULL
          AND ev.visibility IN ('project', 'owner', 'session', 'conversation')
          AND ev.occurred_at >= $2::timestamptz
          AND ev.occurred_at < $3::timestamptz
          /*BOUND*/
        ORDER BY ev.occurred_at /*DIR*/, ev.seq /*DIR*/
        LIMIT $4::bigint
    ) e
    ORDER BY e.occurred_at /*DIR*/, e.seq /*DIR*/
    LIMIT $4::bigint
) raw
LEFT JOIN checklist.tickets t
  ON raw.entity_kind IN ('task', 'ticket')
 AND (t.project_id, t.id) = (raw.project_id, raw.entity_id)
 AND NOT t.trashed AND NOT t.purged
ORDER BY raw.occurred_at /*DIR*/, raw.seq /*DIR*/
