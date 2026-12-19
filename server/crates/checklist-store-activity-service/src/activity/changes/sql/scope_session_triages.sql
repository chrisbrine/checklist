SELECT DISTINCT project_id::text, triage_id::text
FROM checklist.triage_orchestrations
WHERE project_id = ANY($1::text[]) AND session_id = $2 AND ended_at IS NULL
