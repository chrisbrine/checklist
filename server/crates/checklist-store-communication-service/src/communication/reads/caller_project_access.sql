SELECT a.project_id::text AS project_id,
       a.generation::bigint AS grant_generation,
       a.permission,
       a.roles,
       a.attested,
       a.owner_capabilities,
       a.agent,
       a.workspace,
       a.machine,
       p.archived,
       EXISTS (
           SELECT 1 FROM checklist.session_projects sp
           WHERE sp.project_id = a.project_id
             AND sp.session_id = a.session_id
             AND sp.workspace_id IS NOT DISTINCT FROM a.workspace_id
             AND sp.status = 'active'
             AND sp.generation = $2
       ) AS session_project_current
FROM checklist.broker_project_access($1, NULL) a
JOIN checklist.projects p ON p.id = a.project_id
WHERE a.session_generation = $2
  AND a.project_id = ANY($3::text[])
ORDER BY a.project_id COLLATE "C"
