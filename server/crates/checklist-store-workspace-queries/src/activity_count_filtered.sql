-- Browser or text-filtered count for one monthly partition window [start_at, end_at).
-- $1 projects, $2 floor, $3 head, $4 start_at, $5 end_at, $6 text, $7 owner.
SELECT count(*)::bigint
FROM unnest($1::text[]) AS allowed(project_id)
CROSS JOIN LATERAL (
    SELECT ev.project_id, ev.occurred_at, ev.seq, ev.entity_kind, ev.entity_id,
           ev.visibility, ev.kind, ev.payload
    FROM checklist.events ev
    WHERE ev.project_id = allowed.project_id
      AND ev.project_id IS NOT NULL
      AND ev.visibility IN ('project', 'owner', 'session', 'conversation')
      AND ev.occurred_at >= $4::timestamptz
      AND ev.occurred_at < $5::timestamptz
    OFFSET 0
) e
LEFT JOIN checklist.tickets t
  ON e.entity_kind IN ('task', 'ticket')
 AND (t.project_id, t.id) = (e.project_id, e.entity_id)
 AND NOT t.trashed AND NOT t.purged
WHERE e.seq > $2::bigint AND e.seq <= $3::bigint
  AND ($7::boolean
    OR (e.visibility IN ('project', 'owner') AND t.id IS NOT NULL
        AND e.occurred_at >= COALESCE(t.created_at, '-infinity'::timestamptz)))
  AND ($6::text = ''
    OR strpos(lower(left(e.kind, 128)), lower($6)) > 0
    OR strpos(lower(replace(left(e.kind, 128), '_', ' ')), lower($6)) > 0
    OR strpos(lower(CASE WHEN jsonb_typeof(e.payload->'reason') = 'string'
         THEN NULLIF(left(e.payload->>'reason', 256), '') END), lower($6)) > 0)
