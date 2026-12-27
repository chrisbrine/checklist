-- Server-wide deterministic `project_counts` ranking BEFORE preview/page cap
-- (CL-901 Advice #1 and CL-909 handoff: open tickets DESC, natural name ASC, storage_order ASC, id ASC).
-- $1 projects (text[], active and <= 2048), $2 offset (bigint), $3 limit (bigint).
WITH open_counts AS (
    SELECT t.project_id, count(*)::bigint AS ticket_count
    FROM checklist.tickets t
    JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
    WHERE t.project_id = ANY($1::text[])
      AND NOT t.purged
      AND NOT t.trashed
      AND NOT t.archived
      AND COALESCE(s.category, '') NOT IN ('done', 'completed', 'canceled', 'cancelled')
    GROUP BY t.project_id
),
ranked AS (
    SELECT p.id::text AS id,
           COALESCE(c.ticket_count, 0)::bigint AS ticket_count,
           row_number() OVER (
               ORDER BY COALESCE(c.ticket_count, 0) DESC,
                        p.name COLLATE checklist.ticket_label_order ASC,
                        p.storage_order ASC,
                        p.id COLLATE "C" ASC
           ) AS ordinal
    FROM checklist.projects p
    LEFT JOIN open_counts c ON c.project_id = p.id
    WHERE p.id = ANY($1::text[])
),
projected AS (
    SELECT r.ordinal,
           jsonb_build_object(
               'id', r.id,
               'project_id', r.id,
               'ticket_count', r.ticket_count::text
           ) AS row_data
    FROM ranked r
)
SELECT count(*)::bigint AS total,
       COALESCE(
           encode(
               checklist.owner_inbox_digest(
                   sha256(convert_to(p.row_data::text, 'UTF8')) ORDER BY p.ordinal
               ),
               'hex'
           ),
           ''
       ) AS basis,
       COALESCE(
           jsonb_agg(p.row_data ORDER BY p.ordinal)
               FILTER (WHERE p.ordinal > $2 AND p.ordinal <= $2 + $3),
           '[]'::jsonb
       ) AS rows
FROM projected p
