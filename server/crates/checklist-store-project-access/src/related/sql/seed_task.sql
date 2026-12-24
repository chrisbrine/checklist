SELECT t.id::text,
       t.key,
       t.title,
       COALESCE(t.brief, '') AS brief,
       t.epic_id::text,
       COALESCE(t.kind, 'work') AS kind,
       COALESCE(t.details->'acceptance', '[]'::jsonb) AS acceptance,
       COALESCE(t.details->'tag_ids', '[]'::jsonb) AS tag_ids
FROM checklist.tickets t
WHERE t.project_id = $1::text
  AND t.id = $2::text
  AND NOT t.purged
  AND NOT t.trashed
