SELECT s.id::text,s.provider,COALESCE(s.details->>'label',initcap(s.provider)||' · '||left(s.id::text,8)) AS label
FROM checklist.agents_roster_sessions r
JOIN checklist.session_projects sp ON sp.project_id=r.project_id AND sp.session_id=r.session_id
JOIN checklist.sessions s ON s.id=r.session_id
WHERE r.project_id=$1 AND r.is_current AND sp.status='active'
  AND s.state='active' AND s.ended_at IS NULL
  AND (s.id=ANY($2::text[]) OR COALESCE(s.details->>'label',initcap(s.provider)||' · '||left(s.id::text,8))=ANY($2::text[]))
ORDER BY s.id
