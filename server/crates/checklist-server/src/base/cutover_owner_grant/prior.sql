SELECT generation=$3 AND workspace_id IS NULL AND capabilities='{}' AND revoked_at IS NULL
FROM checklist.project_grants
WHERE project_id=$1 COLLATE "C" AND issuer_id=$2 COLLATE "C"
FOR UPDATE
