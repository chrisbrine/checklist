WITH matched AS (
   SELECT r.* FROM checklist.relations r WHERE r.project_id=$1 AND r.source_task_id=$2 AND r.state<>'removed'
   UNION ALL
   SELECT r.* FROM checklist.relations r
   WHERE r.project_id=$1 AND r.target_task_id=$2 AND r.source_task_id IS DISTINCT FROM $2 AND r.state<>'removed'
 )
 SELECT jsonb_build_object(
   'id', r.id, 'project_id', r.project_id, 'task_id', $2::text,
   'revision', r.revision::text, 'relation', r.relation,
   'source_id', r.source_task_id, 'target_id', r.target_task_id,
   'target_key', target.key, 'required', r.required, 'state', r.state,
   'other', CASE WHEN r.source_task_id = $2 THEN jsonb_build_object(
     'id', target.id, 'project_id', target.project_id, 'key', target.key, 'title', target.title,
     'status_name', COALESCE(ts.name, 'Unknown'),
     'status_category', checklist.ticket_counter_category(target.readiness, ts.category)
   ) ELSE jsonb_build_object(
     'id', source.id, 'project_id', source.project_id, 'key', source.key, 'title', source.title,
     'status_name', COALESCE(ss.name, 'Unknown'),
     'status_category', checklist.ticket_counter_category(source.readiness, ss.category)
   ) END,
   'satisfied', CASE WHEN r.relation = 'depends_on' THEN (
     r.state <> 'unresolved'
     AND NOT target.purged AND NOT target.trashed
     AND COALESCE(target.details->>'disposition', 'open') <> 'superseded'
     AND ts.category IN ('done', 'completed')
   ) END,
   'reason', nullif(btrim(r.details->>'reason'), '')
 )
 FROM matched r
 JOIN checklist.tickets source ON (source.project_id, source.id) = (r.project_id, r.source_task_id)
 JOIN checklist.tickets target ON (target.project_id, target.id) = (r.project_id, r.target_task_id)
 LEFT JOIN checklist.statuses ss ON (ss.project_id, ss.id) = (source.project_id, source.status_id)
 LEFT JOIN checklist.statuses ts ON (ts.project_id, ts.id) = (target.project_id, target.status_id)
 WHERE NOT source.trashed AND NOT source.purged AND NOT target.trashed AND NOT target.purged
 ORDER BY r.created_at DESC NULLS LAST, r.id LIMIT $3 OFFSET $4
