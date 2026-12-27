SELECT t.revision::text, t.trashed, p.taxonomy_revision::text,
       p.policy_revision::text, p.revision::text,
       COALESCE(f.max_seq, 0), COALESCE(f.event_count, 0),
       COALESCE((SELECT sum(revision)::text FROM checklist.agents_scope_revision
         WHERE project_id=$1 AND family='sessions'), '0')
FROM checklist.tickets t
JOIN checklist.projects p ON p.id=t.project_id
LEFT JOIN LATERAL (
    SELECT max(max_seq) AS max_seq, sum(event_count)::bigint AS event_count
    FROM checklist.event_fence_counters
    WHERE project_id=$1 AND project_id<>''
      AND ($3::boolean OR family NOT IN ('request','human_request'))
      AND family=ANY('{task,ticket,group,triage,attempt,status,tag,taxonomy,manifest,session,import_receipt,integration,request,human_request,attachment,object,relation,review,review_request,finding,batch,policy,project,project_settings}'::text[])
) f ON true
WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged
