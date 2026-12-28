-- Both channels filter the same bounded display values before counting and paging.
WITH visible AS MATERIALIZED (
    SELECT e.id, e.project_id, e.occurred_at, e.seq, t.id AS task_id,
           left(e.kind, 128) AS kind,
           CASE WHEN jsonb_typeof(e.payload->'reason') = 'string'
                THEN NULLIF(left(e.payload->>'reason', 256), '') END AS reason
    FROM unnest($1::text[]) AS allowed(project_id)
    CROSS JOIN LATERAL (
        SELECT id, project_id, occurred_at, seq, entity_kind, entity_id, visibility, kind, payload
        FROM checklist.events
        WHERE project_id = allowed.project_id AND seq > $9 AND seq <= $2
          AND occurred_at BETWEEN $7::timestamptz AND $8::timestamptz
        OFFSET 0
    ) e
    LEFT JOIN checklist.tickets t
      ON e.entity_kind IN ('task', 'ticket')
     AND (t.project_id, t.id) = (e.project_id, e.entity_id)
     AND NOT t.trashed AND NOT t.purged
    WHERE (($6::boolean AND e.visibility IN ('project', 'owner', 'session', 'conversation'))
        OR (e.visibility IN ('project', 'owner') AND t.id IS NOT NULL
            AND e.occurred_at >= COALESCE(t.created_at, '-infinity'::timestamptz)))
), matching AS MATERIALIZED (
    SELECT * FROM visible WHERE $3 = ''
        OR strpos(lower(kind), lower($3)) > 0
        OR strpos(lower(replace(kind, '_', ' ')), lower($3)) > 0
        OR strpos(lower(reason), lower($3)) > 0
), coverage AS (
    -- The head freezes appends, but trash and restore can change old event
    -- membership (or just the ticket link in an owner audit row).
    SELECT count(*) AS total,
           encode(checklist.owner_inbox_digest(
               int8send(seq) || boolsend(task_id IS NOT NULL) ORDER BY seq
           ), 'hex') AS basis
    FROM matching
), page AS (
    SELECT * FROM matching ORDER BY occurred_at DESC, seq DESC OFFSET $4 LIMIT $5
)
SELECT (SELECT total FROM coverage) AS total, (SELECT basis FROM coverage) AS basis,
       COALESCE(jsonb_agg(jsonb_build_object(
           'id', id, 'project_id', project_id, 'kind', kind, 'created_at', occurred_at,
           'data', jsonb_strip_nulls(jsonb_build_object('reason', reason)), 'task_id', task_id
       ) ORDER BY occurred_at DESC, seq DESC), '[]'::jsonb) AS rows
FROM page
