INSERT INTO checklist.attachments (project_id,id,task_id,revision,name,mode,availability,sha256,size,details,created_at)
VALUES ($1,$2,$3,$4,$5,'external_reference','available',$6,$7,$8,clock_timestamp())
ON CONFLICT (project_id,id) DO UPDATE SET
    revision=excluded.revision, name=excluded.name, sha256=excluded.sha256,
    size=excluded.size, availability='available', details=attachments.details || excluded.details
WHERE attachments.task_id=$3 AND attachments.revision=$9
    AND attachments.mode='external_reference' AND NOT attachments.unlinked
