WITH matched AS (
   SELECT r.* FROM checklist.relations r WHERE r.project_id=$1 AND r.source_task_id=$2
   UNION ALL
   SELECT r.* FROM checklist.relations r
   WHERE r.project_id=$1 AND r.target_task_id=$2 AND r.source_task_id IS DISTINCT FROM $2
 )
 SELECT jsonb_build_object('id',r.id,'project_id',r.project_id,'task_id',$2::text,
   'revision',r.revision::text,'relation',r.relation,'source_id',r.source_task_id,'target_id',r.target_task_id,
   'target_key',target.key,'required',r.required,'state',r.state)
 FROM matched r
 JOIN checklist.tickets source ON (source.project_id,source.id)=(r.project_id,r.source_task_id)
 JOIN checklist.tickets target ON (target.project_id,target.id)=(r.project_id,r.target_task_id)
 WHERE NOT source.trashed AND NOT source.purged AND NOT target.trashed AND NOT target.purged
 ORDER BY r.created_at DESC NULLS LAST,r.id LIMIT $3 OFFSET $4
