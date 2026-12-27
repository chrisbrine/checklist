WITH members AS (
  SELECT m.triage_id,s.id,s.name,s.category,t.active_attempt_id FROM checklist.triage_memberships m
  JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id LEFT JOIN checklist.statuses s
  ON s.project_id=t.project_id AND s.id=t.status_id
  WHERE m.project_id=$1 AND m.triage_id=ANY($2::text[]) AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
), counts AS (
  SELECT triage_id,COALESCE(name,'') name,COALESCE(category,'unknown') category,count(*) count
    FROM members GROUP BY triage_id,name,category
), holder AS (
  SELECT DISTINCT ON (o.triage_id) o.triage_id,o.session_id,o.state,s.provider,
      o.details->>'actor_display' AS actor_display,
      s.authorization_generation=o.authorization_generation AND s.ended_at IS NULL AS current
  FROM checklist.triage_orchestrations o LEFT JOIN checklist.sessions s ON s.id=o.session_id
  WHERE o.project_id=$1 AND o.triage_id=ANY($2::text[])
  ORDER BY o.triage_id,o.ended_at DESC NULLS FIRST,o.revision DESC
), summary AS (
  SELECT triage_id,count(*) total,count(DISTINCT id)=1 AS uniform,min(id) item,min(name) label,min(category) category,
      count(*) FILTER(WHERE active_attempt_id IS NOT NULL OR category='active') working
    FROM members GROUP BY triage_id
)
SELECT g.id::text, jsonb_build_object('id',g.id,'project_id',g.project_id,'revision',g.revision,'kind','triage',
  'key',g.key,'name',g.name,'purpose',COALESCE(g.details->>'purpose',''),'phase',COALESCE(g.details->>'phase',''),
  'archived',g.archived,'member_count',COALESCE(s.total,0),
  'status_state',CASE WHEN COALESCE(s.uniform,false) THEN 'uniform' ELSE 'mixed' END,
  'status_id',CASE WHEN COALESCE(s.uniform,false) THEN s.item END,
  'status_name',CASE WHEN COALESCE(s.uniform,false) THEN s.label ELSE 'Mixed' END,
  'status_category',CASE WHEN COALESCE(s.uniform,false) THEN s.category ELSE 'mixed' END,
  'member_status_counts',COALESCE((SELECT jsonb_agg(jsonb_build_object('name',c.name,'category',c.category,'count',c.count) ORDER BY
    CASE lower(c.category) WHEN 'active' THEN 0 WHEN 'in_progress' THEN 0 WHEN 'working' THEN 0
      WHEN 'review' THEN 1 WHEN 'in_review' THEN 1 WHEN 'ready' THEN 2 WHEN 'queued' THEN 3
      WHEN 'blocked' THEN 4 WHEN 'parked' THEN 5 WHEN 'draft' THEN 6
      WHEN 'done' THEN 7 WHEN 'completed' THEN 7 WHEN 'canceled' THEN 8 WHEN 'cancelled' THEN 8 ELSE 99 END,
    c.name) FROM counts c WHERE c.triage_id=g.id),'[]'),
  'member_working_count',COALESCE(s.working,0),
  'active_attention',COALESCE(h.state='active',false) OR COALESCE(s.working,0)>0)
  || CASE WHEN h.state IS NOT NULL THEN jsonb_build_object('orchestration',jsonb_build_object(
       'session_id',h.session_id,'state',h.state,'provider',COALESCE(h.provider,''),'actor_display',COALESCE(h.actor_display,'')))
       ELSE '{}'::jsonb END
  || CASE WHEN h.state='active' THEN jsonb_build_object('orchestration_connection',
       CASE WHEN h.current THEN 'current' ELSE 'recovery_required' END) ELSE '{}'::jsonb END
FROM checklist.triages g LEFT JOIN summary s ON s.triage_id=g.id LEFT JOIN holder h ON h.triage_id=g.id
WHERE g.project_id=$1 AND g.id=ANY($2::text[])
