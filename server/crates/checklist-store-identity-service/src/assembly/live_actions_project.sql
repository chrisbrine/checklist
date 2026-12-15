SELECT project_id::text AS project,generation::bigint,permission,roles,
       attested,owner_capabilities,agent,workspace,machine
FROM checklist.broker_project_access($1,$2)
