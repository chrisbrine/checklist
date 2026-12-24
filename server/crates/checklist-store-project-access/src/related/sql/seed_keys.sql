SELECT t.id::text, t.key
FROM checklist.tickets t
WHERE t.project_id = $1::text
  AND NOT t.purged
  AND NOT t.trashed
  AND ($2::boolean OR NOT t.archived)
  AND t.key = ANY($3::text[])
UNION
SELECT t.id::text, t.key
FROM checklist.tickets t
WHERE t.project_id = $1::text
  AND NOT t.purged
  AND NOT t.trashed
  AND ($2::boolean OR NOT t.archived)
  AND t.id = ANY($3::text[])
