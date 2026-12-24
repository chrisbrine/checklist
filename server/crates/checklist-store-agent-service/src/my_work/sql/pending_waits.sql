SELECT jsonb_build_object(
    'kind', 'human_request',
    'project_id', r.project_id::text,
    'request_id', r.id::text,
    'task_id', r.task_id::text,
    'key', t.key,
    'title', COALESCE(t.title, r.form->>'title', r.details->>'title', 'Pending request'),
    'label', COALESCE(r.form->>'title', r.details->>'title', 'Pending request'),
    'responsible_role', 'owner',
    'reason', 'Waiting on an unanswered blocking owner request.',
    'next_action', jsonb_build_object('tool', 'session_inbox', 'kind', 'read', 'arguments', jsonb_build_object('project_id', r.project_id::text))
)
FROM checklist.human_requests r
LEFT JOIN checklist.tickets t ON t.project_id = r.project_id AND t.id = r.task_id
WHERE r.project_id = ANY($1::text[]) AND r.requester_session_id = $2
  AND r.state = 'pending' AND r.blocking
ORDER BY r.created_at ASC
OFFSET $4 LIMIT $3
