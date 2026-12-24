SELECT rr.id::text AS review_request_id, rr.revision::bigint AS review_request_revision,
       rr.task_id::text, t.key AS task_key, t.revision::bigint AS task_revision,
       COALESCE((t.details->>'acceptance_revision')::bigint, 1) AS acceptance_revision,
       rr.manifest_id::text, m.revision::bigint AS manifest_revision, rr.gate, rr.state
FROM checklist.review_requests rr
JOIN checklist.tickets t ON t.project_id = rr.project_id AND t.id = rr.task_id
 AND NOT t.purged AND NOT t.trashed AND NOT t.archived
JOIN checklist.manifests m ON m.project_id = rr.project_id AND m.task_id = rr.task_id AND m.id = rr.manifest_id
WHERE rr.project_id = $1::text AND rr.closed_at IS NULL
  AND rr.state NOT IN ('pass','reject','passed','rejected','closed','canceled','cancelled','superseded','resolved','waived','returned','evidence_missing','not_run','blocked')
ORDER BY rr.created_at DESC, rr.id DESC LIMIT 200
