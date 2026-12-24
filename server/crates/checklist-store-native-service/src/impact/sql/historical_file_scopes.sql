SELECT a.task_id::text, h.canonical_path, h.declared_path
FROM checklist.historical_file_scopes h JOIN checklist.attempts a ON a.project_id = h.project_id AND a.id = h.attempt_id
WHERE h.project_id = $1::text ORDER BY h.attempt_id DESC, h.ordinal DESC LIMIT 1000
