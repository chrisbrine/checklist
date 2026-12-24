SELECT m.id::text,
       m.task_id::text,
       COALESCE(m.details->'evidence'->'acceptance_evidence', m.details->'acceptance_evidence', '[]'::jsonb) AS acceptance_evidence
FROM checklist.manifests m
WHERE m.project_id = $1::text
  AND m.task_id = ANY($2::text[])
ORDER BY m.task_id, m.created_at DESC, m.id DESC
LIMIT 150
