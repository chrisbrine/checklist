INSERT INTO checklist.media_records (id,project_id,revision,family,type_id,round_id,item_id,task_id,
   state,origin,authored_at,details,payload_id)
VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,COALESCE($12,'{}'::jsonb),$13)
