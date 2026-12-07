SELECT generation::bigint, revoked_at IS NOT NULL, workspace_id IS NULL AND capabilities='{}'
FROM checklist.project_grants
WHERE project_id=$1 COLLATE "C" AND issuer_id=$2 COLLATE "C"
FOR UPDATE
