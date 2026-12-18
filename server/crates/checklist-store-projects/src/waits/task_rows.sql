(SELECT true AS outgoing, w.project_id::text, w.id::text, w.revision::bigint,
        w.task_id::text, w.parent_id::text, w.state,
        to_char(w.created_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS created_at,
        w.details
 FROM checklist.workflow_records w
 WHERE w.project_id=$1 AND w.family='coordination_wait'
   AND w.task_id=ANY($2::text[]) AND w.state='active'
 ORDER BY w.created_at ASC, w.id ASC LIMIT 200)
UNION ALL
(SELECT false AS outgoing, w.project_id::text, w.id::text, w.revision::bigint,
        w.task_id::text, w.parent_id::text, w.state,
        to_char(w.created_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS created_at,
        w.details
 FROM checklist.workflow_records w
 WHERE w.project_id=$1 AND w.family='coordination_wait'
   AND w.parent_id=ANY($2::text[]) AND w.state='active'
 ORDER BY w.created_at ASC, w.id ASC LIMIT 200)
