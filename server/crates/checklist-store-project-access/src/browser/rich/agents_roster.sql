SELECT jsonb_build_object('id',c.machine_id,'project_id',c.project_id,
   'label',c.label,'session_count',count(*)::text)
 FROM checklist.agents_roster_computers c JOIN checklist.agents_roster_sessions s
   ON (s.project_id,s.machine_id)=(c.project_id,c.machine_id)
 WHERE c.project_id=ANY($1::text[]) AND ($2::text IS NULL OR c.machine_id=$2) AND ($3 OR s.is_current)
 GROUP BY c.project_id,c.machine_id,c.label
 ORDER BY c.project_id,c.label,c.machine_id LIMIT $4 OFFSET $5
