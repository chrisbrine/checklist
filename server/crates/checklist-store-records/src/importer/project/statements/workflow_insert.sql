INSERT INTO checklist.workflow_records (id,project_id,task_id,family,revision,parent_id,
   state,actor,created_at,details,payload_id)
VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,COALESCE($10,'{}'::jsonb),$11)
