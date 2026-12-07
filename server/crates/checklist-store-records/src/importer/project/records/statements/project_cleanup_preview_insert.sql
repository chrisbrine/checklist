INSERT INTO checklist.cleanup_previews (project_id,id,preview_id,task_id,revision,task_revision,
   settings_revision,plan_fingerprint,created_at,expires_at,applied_job_id,historical,details,payload_id)
VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,true,COALESCE($12,'{}'::jsonb),$13)
