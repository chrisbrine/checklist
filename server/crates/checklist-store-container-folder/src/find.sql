-- Every folder binding that may name the observed folder: by name, by key, or as a row of
-- the issuers in its container. `first_session` shows when a binding without a key existed.
-- `revoked` means that the owner ended the binding. A restored backup ends it at the moment
-- of its issuer's revocation, and the row is then only not live. `open` means that the
-- asking issuer ($4) can still reach the project.
SELECT w.id::text,w.machine_id::text,w.project_id::text,w.root_ref::text,
       w.root_fingerprint::bytea AS fingerprint,w.folder_key::text,w.folder_path::text,
       w.revoked_at IS NOT NULL AND w.revoked_at IS DISTINCT FROM m.revoked_at AS revoked,
       w.revoked_at IS NULL AND NOT p.archived AND m.revoked_at IS NULL
           AND g.issuer_id IS NOT NULL AS live,
       NOT p.archived AND asking.issuer_id IS NOT NULL AS open,
       CASE WHEN w.folder_key IS NULL THEN (
           SELECT floor(extract(epoch FROM min(i.created_at))*1000000)::bigint
           FROM checklist.identity_broker_sessions b
           JOIN checklist.issuer_bindings i ON i.id=b.session_id
           WHERE b.workspace_id=w.id
       ) END AS first_session
FROM checklist.workspace_grants w
JOIN checklist.projects p ON p.id=w.project_id
JOIN checklist.issuer_bindings m ON m.id=w.machine_id
LEFT JOIN checklist.project_grants g ON g.issuer_id=w.machine_id AND g.project_id=w.project_id
     AND (g.workspace_id IS NULL OR g.workspace_id=w.id) AND g.revoked_at IS NULL
LEFT JOIN checklist.project_grants asking ON asking.issuer_id=$4
     AND asking.project_id=w.project_id AND asking.revoked_at IS NULL
WHERE checklist.container_scope(w.binding_scope) AND w.root_ref LIKE 'container-folder:%'
  AND (w.root_ref=$1 OR w.folder_key=$2 OR w.machine_id=ANY($3))
ORDER BY w.id
