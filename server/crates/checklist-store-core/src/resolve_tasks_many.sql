SELECT t.id::text AS id, t.key
FROM checklist.tickets t
WHERE t.project_id = $1 AND t.id = ANY($2::text[])
UNION
SELECT t.id::text AS id, t.key
FROM checklist.tickets t
WHERE t.project_id = $1 AND t.key = ANY($2::text[])
