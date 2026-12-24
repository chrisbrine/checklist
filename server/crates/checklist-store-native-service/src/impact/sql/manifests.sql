SELECT m.id::text, m.task_id::text, m.revision::bigint, encode(m.digest, 'hex') AS digest,
       m.acceptance_revision::bigint, COALESCE(m.details->'evidence', m.details) AS evidence,
       m.details->>'author_principal' AS author_principal
FROM checklist.manifests m WHERE m.project_id = $1::text AND m.task_id = ANY($2::text[])
ORDER BY m.task_id, m.created_at DESC, m.id DESC LIMIT 200
