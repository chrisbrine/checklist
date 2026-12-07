INSERT INTO checklist.backup_generations (id,revision,state,created_at,completed_at,
   manifest_sha256,applied_event_head,object_count,logical_bytes,pinned,details)
VALUES ($1,1,'historical',$2,$3,$4,$5,$6,$7,$8,$9)
