INSERT INTO checklist.workflow_records
(id,project_id,task_id,family,revision,state,details,payload_id)
SELECT $1,p.id,t.id,'legacy_managed_loss',1,'historical',COALESCE($4,'{}'::jsonb),$5
FROM (SELECT 1) source
LEFT JOIN checklist.projects p ON p.id=$2
LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(p.id,$3)
