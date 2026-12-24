SELECT f.id::text, f.task_id::text, f.revision::bigint, f.gate, f.severity, f.state,
       COALESCE(f.details->>'description', f.details->>'summary', f.details->>'title', f.details->>'message', '') AS body
FROM checklist.findings f WHERE f.project_id = $1::text AND f.task_id = ANY($2::text[])
ORDER BY f.created_at DESC, f.id DESC LIMIT 200
