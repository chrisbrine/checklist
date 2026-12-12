SELECT 1
FROM checklist.sessions s
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=$2
JOIN checklist.workspace_grants w ON w.id=COALESCE(g.workspace_id,b.workspace_id)
    AND w.machine_id=s.machine_id AND w.revoked_at IS NULL
JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
JOIN checklist.project_grants m ON m.issuer_id=s.machine_id AND m.project_id=g.project_id
    AND m.revoked_at IS NULL AND (m.workspace_id IS NULL OR m.workspace_id=w.id)
WHERE s.id=$1 AND g.generation=$3 AND g.revoked_at IS NULL
FOR SHARE OF m, w, wc, g
