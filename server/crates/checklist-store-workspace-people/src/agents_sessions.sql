SELECT jsonb_build_object('id',s.session_id,'project_id',s.project_id,
   'machine_id',s.item->>'machine_id','label',s.item->>'label','provider',s.item->>'provider',
   'lifecycle',s.item->>'state','observation',s.item->>'observation_state',
   'role',COALESCE(worker.details->>'role','worker'))
 FROM checklist.agents_roster_sessions s JOIN checklist.sessions worker ON worker.id=s.session_id
 WHERE s.project_id=ANY($1::text[]) AND ($2::text IS NULL OR s.machine_id=$2) AND ($3 OR s.is_current)
 ORDER BY s.project_id,s.machine_id,s.session_id LIMIT $4 OFFSET $5
