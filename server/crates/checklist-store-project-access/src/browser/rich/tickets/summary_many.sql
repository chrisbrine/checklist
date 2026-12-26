SELECT t.project_id,t.id,jsonb_build_object('id',t.id,'project_id',t.project_id,'key',t.key,'title',t.title,
  'revision',t.revision::text,'status_id',s.id,'status_name',s.name,
  'status_category',CASE WHEN t.readiness='draft' AND s.category='queued' THEN 'draft'
     WHEN s.category IN ('in_progress','working') THEN 'active'
     WHEN s.category='in_review' THEN 'review' WHEN s.category='completed' THEN 'done'
     WHEN s.category='cancelled' THEN 'canceled' ELSE s.category END,
  'kind',t.kind,'readiness',t.readiness,'priority',t.priority,'epic_id',t.epic_id,
  'triage_id',m.triage_id,'archived',t.archived,'updated_at',t.updated_at,'order',t.sort_order::text,
  'planned_assignee',CASE WHEN t.assigned_owner THEN 'Owner' WHEN plan.id IS NOT NULL
     THEN COALESCE(plan.details->>'label','Agent') ELSE t.details->'planned_assignee'->>'label' END,
  'actual_assignee',CASE WHEN worker.id IS NOT NULL THEN COALESCE(worker.details->>'label','Agent') END,
  'waiting_for_resource',left(live.wait,200),'active_progress',left(live.progress,200),
  'active_progress_truncated',length(live.progress)>200,
  'tags',COALESCE(tags.list,'[]'::jsonb))
 FROM unnest($1::text[],$2::text[]) WITH ORDINALITY AS req(project_id,id,ord)
 JOIN checklist.tickets t ON (t.project_id,t.id)=(req.project_id,req.id)
 JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
 LEFT JOIN checklist.triage_memberships m
   ON (m.project_id,m.task_id)=(t.project_id,t.id) AND m.exited_at IS NULL
 LEFT JOIN checklist.attempts a
   ON (a.project_id,a.task_id,a.id)=(t.project_id,t.id,t.active_attempt_id) AND a.state='active'
 LEFT JOIN checklist.sessions plan ON plan.id=t.assigned_session_id
 LEFT JOIN checklist.sessions worker ON worker.id=a.session_id
 CROSS JOIN LATERAL (SELECT
   nullif(btrim(regexp_replace(a.details->>'waiting_for_resource','\s+',' ','g')),'') AS wait,
   nullif(btrim(regexp_replace(a.details->>'progress','\s+',' ','g')),'') AS progress) live
 LEFT JOIN LATERAL (
   SELECT jsonb_agg(jsonb_build_object('id',g.id,'name',g.name,'color',g.color) ORDER BY g.sort_order,g.id) AS list
   FROM checklist.ticket_tags link
   JOIN checklist.tags g ON (g.project_id,g.id)=(link.project_id,link.tag_id)
   WHERE link.project_id=t.project_id AND link.ticket_id=t.id
 ) tags ON true
 WHERE NOT t.trashed AND NOT t.purged
 ORDER BY req.ord
