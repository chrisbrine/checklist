SELECT q.id::text, q.task_id::text, m.id::text, q.gate, q.revision::bigint,
       encode(m.digest, 'hex'), m.revision::bigint
FROM checklist.review_requests q
JOIN checklist.manifests m
  ON m.project_id = q.project_id AND m.task_id = q.task_id AND m.id = q.manifest_id
WHERE q.project_id = $1 AND q.id = ANY($2::text[])
