-- Overview summary open-state requests count, exact snoozed/actionable split (CL-901 Advice #4),
-- and first three previews ordered by private `storage_order`.
-- Enforces per-project `tickets_read` gating (no hidden-text search or `task_key` leak) and
-- browser audience exclusions (`readable_request.sql`).
-- $1 request_projects (text[]), $2 trimmed_query (text), $3 like_pattern (text),
-- $4 locale (text), $5 ticket_projects (text[]), $6 is_owner (bool).
WITH matching AS MATERIALIZED (
    SELECT r.storage_order,
           r.owner_snoozed,
           jsonb_strip_nulls(jsonb_build_object(
               'project_id', r.project_id,
               'id', r.id,
               'kind', 'request',
               'title', left(
                   COALESCE(
                       NULLIF(r.form->>'title', ''),
                       NULLIF(r.details->>'title', ''),
                       'Human Request'
                   ),
                   256
               ),
               'state', CASE WHEN r.owner_snoozed THEN 'snoozed' ELSE 'open' END,
               'project_name', left(p.name, 256),
               'task_key', CASE WHEN r.project_id = ANY($5::text[])
                                THEN nullif(left(t.key, 128), '') END
           )) AS row_data
    FROM checklist.human_requests r
    CROSS JOIN (SELECT $6::boolean AS owner) scope
    JOIN checklist.projects p ON p.id = r.project_id
    LEFT JOIN checklist.tickets t ON (t.project_id, t.id) = (r.project_id, r.task_id)
    WHERE r.project_id = ANY($1::text[])
      AND NOT p.archived
      AND r.state NOT IN ('answered', 'canceled', 'cancelled', 'superseded', 'resolved')
      AND (scope.owner OR (/*READABLE_REQUEST*/))
      AND ($2::text = '' OR checklist.ticket_contains(
          COALESCE(r.form->>'title', r.details->>'title', '') || ' ' ||
          CASE WHEN r.project_id = ANY($5::text[]) THEN COALESCE(t.key, '') ELSE '' END ||
          ' ' || p.name,
          $3::text,
          $4::text
      ))
)
SELECT count(*)::bigint AS total,
       count(*) FILTER (WHERE owner_snoozed)::bigint AS snoozed,
       count(*) FILTER (WHERE NOT owner_snoozed)::bigint AS actionable,
       COALESCE(
           (SELECT jsonb_agg(preview.row_data ORDER BY preview.storage_order)
            FROM (
                SELECT storage_order, row_data
                FROM matching
                ORDER BY storage_order ASC
                LIMIT 3
            ) preview),
           '[]'::jsonb
       ) AS rows
FROM matching
