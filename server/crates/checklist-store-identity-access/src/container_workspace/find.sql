SELECT w.id::text,w.machine_id::text,w.project_id::text,
       w.root_fingerprint::bytea AS fingerprint,
       w.revoked_at IS NOT NULL AS revoked,
       NOT p.archived AND m.revoked_at IS NULL AND g.issuer_id IS NOT NULL AS live
FROM checklist.workspace_grants w
JOIN checklist.projects p ON p.id=w.project_id
JOIN checklist.issuer_bindings m ON m.id=w.machine_id
LEFT JOIN checklist.project_grants g ON g.issuer_id=w.machine_id AND g.project_id=w.project_id
     AND (g.workspace_id IS NULL OR g.workspace_id=w.id) AND g.revoked_at IS NULL
WHERE w.root_ref=$2 AND checklist.container_scope(w.binding_scope)
ORDER BY revoked DESC,(w.machine_id=$1) DESC,live DESC,w.id
LIMIT 1
