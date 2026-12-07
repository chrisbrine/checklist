SELECT jsonb_build_object('project_id',r.project_id,'request_id',r.request_id,
    'response_id',r.id,'text', a.payload->'owner_confirmation'->'answer_text',
    'answered_at',coalesce(a.payload->'owner_confirmation'->'answered_at',to_jsonb(r.created_at)))
FROM checklist.events e
JOIN checklist.request_responses r ON r.project_id=e.project_id
    AND r.request_id=e.payload->>'request_id' AND r.id=e.payload->>'response_id'
JOIN checklist.human_requests h ON (h.project_id,h.id)=(r.project_id,r.request_id)
JOIN checklist.events a ON a.project_id=e.project_id AND a.kind='checklist_orchestrator_answer_applied'
    AND a.payload->>'request_id'=r.request_id AND a.payload->>'response_id'=r.id
WHERE e.seq=$1 AND e.kind='human_request_answered' AND e.actor LIKE '%:owner'
    AND e.entity_id=h.task_id AND e.payload->'complete'='true'::jsonb
    AND e.payload->>'form_revision'=r.form_revision::text AND r.origin='legacy_human'
    AND a.payload->>'session_id'=$2 AND a.payload->>'designation_revision'=$3::text
ORDER BY a.seq DESC LIMIT 1
