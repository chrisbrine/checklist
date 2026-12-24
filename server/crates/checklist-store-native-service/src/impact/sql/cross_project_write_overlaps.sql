SELECT r.canonical_path FROM checklist.reservations r
JOIN checklist.attempts a ON a.project_id = r.project_id AND a.id = r.attempt_id AND a.state = 'active'
WHERE r.storage_id = $1::text AND r.path_digest = ANY($2::bytea[]) AND r.project_id <> $4::text
  AND r.scope_kind = 'file' AND r.permission = 'write' AND r.released_at IS NULL
UNION
SELECT r.canonical_path FROM checklist.reservation_path_prefixes p
JOIN checklist.reservations r ON r.project_id = p.project_id AND r.attempt_id = p.attempt_id AND r.ordinal = p.ordinal
JOIN checklist.attempts a ON a.project_id = r.project_id AND a.id = r.attempt_id AND a.state = 'active'
WHERE p.storage_id = $1::text AND p.prefix_digest = ANY($3::bytea[]) AND r.storage_id = $1::text
  AND r.project_id <> $4::text AND r.scope_kind = 'file' AND r.permission = 'write' AND r.released_at IS NULL
