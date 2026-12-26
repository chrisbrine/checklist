WITH linked AS (
    SELECT DISTINCT e.project_id, e.task_id
    FROM checklist.external_items e
    WHERE e.project_id = ANY($1::text[])
      AND e.disposition IN ('imported', 'linked')
      AND e.task_id IS NOT NULL
)
SELECT t.project_id::text, t.id::text
FROM checklist.tickets t
LEFT JOIN linked l ON l.project_id = t.project_id AND l.task_id = t.id
WHERE t.project_id = ANY($1::text[])
  AND NOT t.trashed
  AND NOT t.purged
  AND l.task_id IS NULL
