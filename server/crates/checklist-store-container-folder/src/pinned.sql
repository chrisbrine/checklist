-- The binding that a conversation enrolled with. A closed conversation, or one without its
-- grant, cannot go on with it.
SELECT w.id::text,w.root_ref LIKE 'container-folder:%' AS folder,
       s.state='active' AND s.ended_at IS NULL AND i.revoked_at IS NULL
       AND EXISTS (
           SELECT FROM checklist.project_grants g
           WHERE g.issuer_id=s.id AND g.project_id=w.project_id AND g.workspace_id=w.id
             AND g.revoked_at IS NULL
       ) AS open
FROM checklist.identity_broker_sessions b
JOIN checklist.workspace_grants w ON w.id=b.workspace_id
JOIN checklist.sessions s ON s.id=b.session_id
JOIN checklist.issuer_bindings i ON i.id=s.id
WHERE b.session_id=$1
