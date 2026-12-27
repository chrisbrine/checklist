SELECT jsonb_build_object(
  'id', e.id, 'project_id', e.project_id, 'key', e.key, 'title', e.name,
  'summary', COALESCE(e.details->>'summary', e.details->>'brief', ''),
  'revision', e.revision::text, 'archived', e.archived,
  'status', COALESCE(e.details->>'status', CASE WHEN e.archived THEN 'archived' ELSE 'active' END),
  'ticket_count', stats.total::text,
  'completed_count', stats.completed::text,
  'brief', CASE WHEN $2::text IS NOT NULL THEN COALESCE(e.details->>'brief', e.details->>'summary', '') END
)
FROM checklist.epics e
CROSS JOIN LATERAL (
  SELECT count(*) AS total,
         count(*) FILTER (WHERE s.category IN ('done', 'completed')) AS completed
  FROM checklist.tickets t
  LEFT JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
  WHERE t.project_id = e.project_id AND t.epic_id = e.id AND NOT t.trashed AND NOT t.purged
) stats
WHERE e.project_id = $1
  AND ($2::text IS NULL OR e.id = $2)
  AND ($3::boolean IS NULL OR e.archived = $3)
  AND ($4::text = '' OR strpos(
    casefold((e.key || ' ' || e.name || ' ' || COALESCE(e.details->>'summary', '') || ' '
              || COALESCE(e.details->>'brief', '')) COLLATE "pg_unicode_fast"),
    casefold($4 COLLATE "pg_unicode_fast")) > 0)
ORDER BY e.storage_order LIMIT $5 OFFSET $6
