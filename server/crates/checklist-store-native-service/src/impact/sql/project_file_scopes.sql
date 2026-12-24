SELECT a.task_id::text, r.canonical_path, r.declared_path, (r.released_at IS NULL AND a.state = 'active') AS active
FROM checklist.reservations r JOIN checklist.attempts a ON a.project_id = r.project_id AND a.id = r.attempt_id
WHERE r.project_id = $1::text AND r.scope_kind = 'file'
ORDER BY (r.released_at IS NULL AND a.state = 'active') DESC, a.started_at DESC NULLS LAST, r.attempt_id DESC, r.ordinal DESC LIMIT 1000
