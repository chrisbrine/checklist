SELECT DISTINCT r.storage_id::text
FROM checklist.attempts a
JOIN checklist.reservations r ON r.project_id = a.project_id AND r.attempt_id = a.id
WHERE a.project_id = $1::text AND a.state = 'active'
  AND r.released_at IS NULL AND r.scope_kind = 'file' AND r.storage_id IS NOT NULL
ORDER BY 1 LIMIT 32
