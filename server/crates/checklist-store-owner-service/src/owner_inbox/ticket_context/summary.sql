WITH messages AS NOT MATERIALIZED ({visible_messages}),
directions AS NOT MATERIALIZED (
    SELECT m.* FROM messages m
    WHERE m.origin='owner_verified' AND m.requires_action
      AND m.details->'retracted' IS DISTINCT FROM 'true'::jsonb
      AND NOT EXISTS (SELECT FROM checklist.direction_dispositions d
          WHERE (d.project_id,d.task_id,d.direction_id)=(m.project_id,m.task_id,m.id))
), open_findings AS (
    SELECT id,revision,gate,severity,details,created_at FROM checklist.findings
    WHERE project_id=$1 AND task_id=$2 AND state='open'
), pending_requests AS (
    SELECT id,revision,form_revision,form,blocking,created_at FROM checklist.human_requests
    WHERE project_id=$1 AND task_id=$2 AND state='pending'
), attempts AS NOT MATERIALIZED (
    SELECT a.*,s.details->>'label' AS handler_display,
        jsonb_strip_nulls(jsonb_build_object('id',a.id,'project_id',a.project_id,'task_id',a.task_id,
          'phase',a.phase,'state',a.state,'revision',a.revision,'session_id',a.session_id,
          'principal',a.principal,'handler_display',s.details->>'label','started_at',a.started_at,
          'ended_at',a.ended_at,'last_checkpoint',a.details->'last_checkpoint',
          'progress',left(a.details->>'progress',1200),'manifest_id',a.manifest_id,
          'review_request_id',a.review_request_id,'gate',a.gate)) AS value
    FROM checklist.attempts a LEFT JOIN checklist.sessions s ON s.id=a.session_id
    WHERE a.project_id=$1 AND a.task_id=$2
), batches AS MATERIALIZED (
    SELECT b.id,b.triage_id,b.phase,b.revision,b.created_at,b.digest,
        g.key AS triage_key,g.name AS triage_name
    FROM checklist.batches b LEFT JOIN checklist.triages g ON (g.project_id,g.id)=(b.project_id,b.triage_id)
    WHERE b.project_id=$1 AND EXISTS (
        SELECT FROM checklist.batch_members m
        WHERE (m.project_id,m.batch_id,m.task_id)=(b.project_id,b.id,$2))
), counts AS (
    SELECT (SELECT count(*) FROM directions) AS unresolved_directions,
      (SELECT count(*) FROM open_findings) AS unresolved_findings,
      (SELECT count(*) FROM open_findings WHERE severity <> 'advice') AS blocking_findings,
      (SELECT count(*) FROM pending_requests) AS pending_requests,
      (SELECT count(*) FROM pending_requests WHERE blocking) AS blocking_requests,
      (SELECT count(*) FROM checklist.review_requests
       WHERE project_id=$1 AND task_id=$2 AND closed_at IS NULL
         AND state IN ('queued','active','claimed','blocked','evidence_requested','human_pending')) AS pending_reviews,
      (SELECT count(*) FROM attempts) AS attempts,
      (SELECT count(*) FROM messages) AS messages,
      (SELECT count(*) FROM batches) AS batches
)
SELECT jsonb_build_object(
 'counts',to_jsonb(counts),'truncated',unresolved_directions>25 OR unresolved_findings>25
    OR pending_requests>25 OR pending_reviews>25 OR messages>10 OR batches>10
    OR attempts>CASE WHEN EXISTS (SELECT FROM attempts WHERE id=$4 AND state='active') THEN 2 ELSE 1 END,
 'handler',(SELECT value FROM attempts WHERE id=$4 AND state='active'),
 'prior_handler',(SELECT value FROM attempts WHERE id IS DISTINCT FROM $4
                  ORDER BY started_at DESC NULLS LAST,id DESC LIMIT 1),
 'recent_messages',COALESCE((SELECT jsonb_agg(item ORDER BY storage_order) FROM (
    SELECT storage_order,jsonb_build_object('id',id,'project_id',project_id,'task_id',task_id,
        'revision',revision,'kind',kind,'author',author,'body',left(body,1200),
        'body_truncated',length(body)>1200,'created_at',created_at) AS item
    FROM messages ORDER BY storage_order DESC LIMIT 10) latest),'[]'::jsonb),
 'unresolved_directions',COALESCE((SELECT jsonb_agg(item ORDER BY storage_order) FROM (
    SELECT storage_order,jsonb_build_object('id',id,'project_id',project_id,'task_id',task_id,
        'revision',revision,'kind',kind,'body',left(body,1200),'body_truncated',length(body)>1200,
        'requires_action',true,'origin','human_ui','created_at',created_at) AS item
    FROM directions ORDER BY storage_order LIMIT 25) rows),'[]'::jsonb),
 'unresolved_findings',COALESCE((SELECT jsonb_agg(to_jsonb(rows) ORDER BY created_at,id) FROM (
    SELECT id,revision,gate,severity,created_at,left(details->>'description',1200) AS description
    FROM open_findings ORDER BY created_at,id LIMIT 25) rows),'[]'::jsonb),
 'pending_requests',COALESCE((SELECT jsonb_agg(to_jsonb(rows) ORDER BY created_at,id) FROM (
    SELECT id,revision,form_revision,blocking,created_at,left(form->>'title',1200) AS title
    FROM pending_requests ORDER BY created_at,id LIMIT 25) rows),'[]'::jsonb),
 'epic',(SELECT jsonb_build_object('id',e.id,'key',e.key,'name',e.name,'revision',e.revision,
                                    'project_id',e.project_id,'context_complete',false)
         FROM checklist.tickets t JOIN checklist.epics e ON (e.project_id,e.id)=(t.project_id,t.epic_id)
         WHERE t.project_id=$1 AND t.id=$2),
 'triages',COALESCE((SELECT jsonb_agg(jsonb_build_object('id',g.id,'key',g.key,'name',g.name,
                 'revision',g.revision,'project_id',g.project_id,'context_complete',false,'members_complete',false))
         FROM checklist.triage_memberships m JOIN checklist.triages g
           ON (g.project_id,g.id)=(m.project_id,m.triage_id)
         WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL),'[]'::jsonb),
 'batch_count',batches,'batches',COALESCE((SELECT jsonb_agg(to_jsonb(rows) ORDER BY created_at,id) FROM (
     SELECT id,triage_id,phase,revision,created_at,triage_key,triage_name,encode(digest,'hex') AS digest,
         false AS members_complete,false AS outcomes_loaded
     FROM batches ORDER BY created_at DESC NULLS LAST,id DESC LIMIT 10) rows),'[]'::jsonb),
 'review_requirements',(SELECT jsonb_build_object('manifest_id',m.id,
       'policy_revision',m.policy_revision,'required_gates',m.details->'required_gates')
       FROM checklist.manifests m WHERE m.project_id=$1 AND m.task_id=$2 AND m.id=$5))
FROM counts
