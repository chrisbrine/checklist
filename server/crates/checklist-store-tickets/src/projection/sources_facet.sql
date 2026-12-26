SELECT jsonb_build_object(
    'id', e.provider_id,
    'name', CASE e.provider_id
        WHEN 'github' THEN 'GitHub'
        WHEN 'sentry' THEN 'Sentry'
        WHEN 'gitea' THEN 'Gitea'
        ELSE e.provider_id END,
    'count', count(DISTINCT (e.project_id, e.task_id))::bigint
)
FROM checklist.external_items e
JOIN checklist.tickets t ON t.project_id = e.project_id AND t.id = e.task_id
WHERE e.project_id = ANY($1::text[])
  AND e.disposition IN ('imported', 'linked')
  AND e.task_id IS NOT NULL
  AND NOT t.trashed
  AND NOT t.purged
GROUP BY e.provider_id
ORDER BY e.provider_id
LIMIT 64
