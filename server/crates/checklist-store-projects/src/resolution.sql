-- CL-637: every project the session can act in now, with the route of its grant
-- and live action capabilities so callers read broker_project_access once per tx.
-- `home` marks the project of the enrollment binding; `folder` and `container`
-- describe that binding's workspace.
SELECT a.project_id::text AS id, a.generation::bigint AS generation,
       p.name, p.key_prefix, p.archived, p.revision::bigint AS revision,
       p.storage_order::bigint AS storage_order,
       a.project_id=a.primary_project AS home,
       a.workspace_id IS NULL AS all_projects,
       COALESCE(w.root_ref ~ '^container-folder:[0-9a-f]{64}$'
                AND checklist.container_scope(w.binding_scope), false) AS folder,
       COALESCE(checklist.container_scope(w.binding_scope), false) AS container,
       a.permission, a.roles, a.attested, a.owner_capabilities,
       a.agent, a.workspace, a.machine
FROM checklist.broker_project_access($1,NULL) a
JOIN checklist.projects p ON p.id=a.project_id
LEFT JOIN checklist.workspace_grants w ON w.id=a.workspace_id
ORDER BY a.project_id LIMIT $2
