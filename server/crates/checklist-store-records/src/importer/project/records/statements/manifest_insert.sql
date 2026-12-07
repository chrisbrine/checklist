INSERT INTO checklist.manifests (project_id,id,revision,task_id,attempt_id,digest,
   acceptance_revision,policy_revision,created_at,details,payload_id)
VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,COALESCE($10,'{}'::jsonb),$11)
