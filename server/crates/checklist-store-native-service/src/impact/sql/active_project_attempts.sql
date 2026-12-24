SELECT a.id::text AS attempt_id, a.revision::bigint AS attempt_revision, a.task_id::text,
       t.key AS task_key, a.phase, a.session_id::text, a.review_request_id::text,
       COALESCE(r.canonical_path, '') AS canonical_path, COALESCE(r.declared_path, '') AS declared_path,
       COALESCE(r.permission, '') AS permission, (r.ordinal IS NOT NULL) AS has_reservation
FROM checklist.attempts a
JOIN checklist.tickets t ON t.project_id = a.project_id AND t.id = a.task_id
 AND NOT t.purged AND NOT t.trashed AND NOT t.archived
LEFT JOIN checklist.reservations r ON r.project_id = a.project_id AND r.attempt_id = a.id
 AND r.scope_kind = 'file' AND r.released_at IS NULL
WHERE a.project_id = $1::text AND a.state = 'active'
ORDER BY a.task_id, a.id, r.ordinal NULLS FIRST LIMIT 500
