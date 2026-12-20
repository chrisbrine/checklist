SELECT a.project_id::text AS project,a.generation::bigint,a.permission,a.roles,
       a.attested,a.owner_capabilities,a.agent,a.workspace,a.machine
FROM checklist.broker_primary(NULL,$1) bp
CROSS JOIN LATERAL checklist.broker_project_access($1,bp.project_id) a
