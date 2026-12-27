SELECT g.project_id,g.id,jsonb_build_object('id',g.id,'project_id',g.project_id,'key',g.key,'name',g.name,
   'purpose',COALESCE(g.details->>'purpose',''),'revision',g.revision::text,'archived',g.archived,
   'member_count',members.total::text,'status_state',CASE WHEN members.total=0 THEN 'empty'
      WHEN members.uniform THEN 'uniform' ELSE 'mixed' END,
   'status_name',CASE WHEN members.uniform THEN members.label END,
   'orchestrator',(SELECT jsonb_build_object('label',COALESCE(o.details->>'actor_display',s.details->>'label','Agent'),
      'provider',s.provider,'current',s.authorization_generation=o.authorization_generation AND s.ended_at IS NULL)
      FROM checklist.triage_orchestrations o JOIN checklist.sessions s ON s.id=o.session_id
      WHERE o.project_id=g.project_id AND o.triage_id=g.id AND o.ended_at IS NULL LIMIT 1))
 FROM unnest($1::text[],$2::text[]) AS req(project_id,id)
 JOIN checklist.triages g ON (g.project_id,g.id)=(req.project_id,req.id)
 CROSS JOIN LATERAL (
    SELECT count(*) total,count(DISTINCT t.status_id)=1 uniform,min(s.name) label
    FROM checklist.triage_memberships m JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
    JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
    WHERE m.project_id=g.project_id AND m.triage_id=g.id AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
 ) members
