-- Visible receipt destinations paged from stored sends position, stripped before counting.
WITH visible AS MATERIALIZED (
    SELECT dest.pos::bigint AS pos,
           t.id::text AS id,
           t.key::text AS key,
           t.title AS title,
           s.name AS status_name
    FROM unnest($2::text[]) WITH ORDINALITY AS dest(task_id, pos)
    JOIN checklist.tickets t
      ON (t.project_id, t.id) = ($1, dest.task_id)
     AND NOT t.trashed AND NOT t.purged
    JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
), total AS (
    SELECT count(*)::bigint AS total_visible FROM visible
), paged AS (
    SELECT pos, id, key, title, status_name
    FROM visible
    WHERE pos > $3
    ORDER BY pos ASC
    LIMIT 51
)
SELECT COALESCE(p.pos, 0::bigint) AS pos,
       tot.total_visible,
       p.id,
       p.key,
       p.title,
       p.status_name
FROM total tot
LEFT JOIN paged p ON true
ORDER BY p.pos ASC NULLS LAST
