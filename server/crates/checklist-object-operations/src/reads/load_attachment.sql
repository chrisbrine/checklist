SELECT a.id::text,a.project_id::text,COALESCE(a.task_id::text,'') AS task_id,
       a.artifact_id::text,a.revision::bigint,a.name,a.mode,
       a.availability,a.size::bigint,encode(a.sha256,'hex') AS sha256,a.keep_original,a.unlinked,
       a.details->>'description' AS description,a.details->>'author' AS author,a.details->>'origin' AS origin
FROM checklist.attachments a LEFT JOIN checklist.tickets t
  ON t.project_id=a.project_id AND t.id=a.task_id
WHERE a.project_id=$1 AND a.id=$2 AND (a.task_id IS NULL OR (NOT t.purged AND NOT t.trashed))
